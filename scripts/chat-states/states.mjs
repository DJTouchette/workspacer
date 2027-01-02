// Every state of the chat transcript, as conversations a scripted hub serves
// (hub.mjs) to the native app and the phone page alike. Paths, names and
// numbers are made up.
//
// A state: { id, group, title, items, row?, reactions?, reply?, stream?, only?,
// native?, phone? }. `items` are `sessions.conversation` items; `row` is laid
// over the session's row; `reply` is what a send gets ("hold" never answers,
// "fail" refuses); `native`/`phone` are capture steps and options (native.py,
// phone.mjs), or `false` to leave that client out. `seen` is how long ago (in
// seconds) the chat was last looked at, for the unseen line; unset, never.
// `workers`: the two agents of hub.mjs are on show too.

const CWD = '/home/dev/acme/uploader';
let clock = 0;
/** Items spaced along a day: `at(minutesAgo)` moves the clock, each item adds `step` seconds. */
const talk = (minutesAgo, ...items) => {
  clock = -minutesAgo * 60;
  return items.flat(Infinity).map((it) => {
    const { after = 6, ...item } = it;
    clock += after;
    return { ...item, ago: -clock };
  });
};
let n = 0;
const you = (text, more = {}) => ({ kind: 'user_message', text, message_id: `u${++n}`, ...more });
const says = (text, more = {}) => ({ kind: 'assistant_text', text, message_id: `m${++n}`, ...more });
const call = (name, input, content = 'ok', more = {}) => {
  const id = `t${++n}`;
  const { decision, running, after = 3, took = 4, ...use } = more;
  return [
    { kind: 'tool_use', id, name, input, after, ...use },
    ...(decision ? [{ kind: 'decision', tool_use_id: id, tool: name, after: 1, ...decision }] : []),
    ...(running ? [] : [{ kind: 'tool_result', tool_use_id: id, content, after: took, ...(more.is_error || (decision && decision.outcome === 'denied') ? { is_error: true } : {}) }]),
  ];
};
const think = (text, after = 2) => ({ kind: 'reasoning', item_id: `r${++n}`, text, after });
const uuid = (i) => `6f1c2e1a-0b5e-4bd8-9f7e-2d6a8a1b9c${(10 + i).toString(16)}`;

const LONG = 'The retry queue drops uploads when the laptop sleeps in the middle of a chunk. I saw it twice this week on the train: the progress bar stays at 60%, the network comes back, and nothing moves until I restart the app. Please find out where the queue loses track of the chunk, fix it so it carries on from the last finished one, and add a test that puts it through a sleep and a wake. Leave the public API as it is, other teams call it.';
const REPLY = 'Fixed. The queue now carries on from the last finished chunk after a sleep, and the new test covers it.';

const work = () => [
  says('I will look at the queue first.'),
  call('Grep', { pattern: 'resume_chunk', path: 'src' }, 'src/queue.rs:88\nsrc/queue.rs:141'),
  call('Read', { file_path: `${CWD}/src/queue.rs` }, '88 fn resume_chunk(&mut self) {\n89     self.next = 0;\n90 }'),
  says('It starts over at zero after a wake. Now the fix.'),
  call('Edit', { file_path: `${CWD}/src/queue.rs`, old_string: '    self.next = 0;', new_string: '    self.next = self.finished + 1;\n    self.wake.notify_one();' }, 'Updated.'),
  call('Write', { file_path: `${CWD}/tests/sleep.rs`, content: '#[test]\nfn carries_on_after_a_sleep() {\n    let queue = Queue::half_done();\n    queue.sleep();\n    queue.wake();\n    assert_eq!(queue.next(), 4);\n}\n' }, 'Written.'),
  call('Bash', { command: 'cargo test --test sleep', description: 'Run the new test' }, 'running 1 test\ntest carries_on_after_a_sleep ... ok\n\ntest result: ok. 1 passed', { took: 48 }),
];
const turn = () => [you('Uploads stop after my laptop sleeps. Can you fix that?'), work(), says(REPLY)];

const TABLE = 'Here is how the three options compare.\n\n| Option | Time to build | Risk | Notes |\n|:--|--:|:-:|:--|\n| Retry in place | 1 day | Low | Keeps the current queue |\n| New queue | 4 days | Medium | Also fixes ordering |\n| Hosted service | 2 days | High | Adds a monthly cost |\n\nI would start with **retry in place**.';
const CODE = 'The whole change is in `resume_chunk`:\n\n```rust\nfn resume_chunk(&mut self) -> Result<()> {\n    // Carry on after the last finished chunk.\n    self.next = self.finished + 1;\n    self.wake.notify_one();\n    Ok(())\n}\n```\n\nRun it with:\n\n```sh\ncargo test --test sleep\n```';
const LONG_REPLY = '## What was wrong\n\nThe queue kept its place in memory and set it to zero on every wake. A sleep in the middle of a chunk looked the same as a new upload, so the server refused the repeat and the queue waited for an answer that never came.\n\n## What I changed\n\n- **The queue** remembers the last finished chunk and carries on after it.\n- **The progress bar** reads from the same place, so it no longer jumps back.\n- A wake now nudges the queue at once:\n  - on macOS from the power notification\n  - on Linux from `logind`\n\n### Order of work\n\n1. Read the queue and its callers\n2. Write a failing test\n3. Fix the place it lost track\n\n> The public API is unchanged. Nothing that calls it needs to move.\n\nSee [queue.rs](src/queue.rs:88) and the [upload guide](https://example.com/uploads). One thing is left: the old progress file is still written. I can remove it if nobody reads it.';

const card = JSON.stringify({ v: 1, title: 'Release check', fallback: 'Everything passed.', bodyHtml: '<table><tr><th>Check</th><th>Result</th></tr><tr><td>Unit tests</td><td>412 passed</td></tr><tr><td>Lint</td><td>Clean</td></tr></table>', actions: [{ kind: 'fill_composer', label: 'Release it', text: 'Release it.' }, { kind: 'view_diff', label: 'queue.rs', path: 'src/queue.rs' }] });

const questions = [
  { header: 'Approach', question: 'How should the queue handle chunks it cannot confirm?', multiSelect: false, options: [
    { label: 'Send again', description: 'Simple. The server ignores a repeat.' },
    { label: 'Ask the server first', description: 'One more request after each wake.' }] },
  { header: 'Checks', question: 'Which checks should run before I commit?', multiSelect: true, options: [{ label: 'cargo test' }, { label: 'Clippy' }, { label: 'Format' }] },
];
const PLAN = '## Carry uploads over a sleep\n\n1. Save the last finished chunk with the upload\n2. Carry on from it after a wake\n3. Show the true progress\n\nTests: a sleep in the middle of a chunk, and the full suite.';
const decided = () => [
  you('Move the upload store to the new format. Nobody can lose an upload.'),
  says('Two things decide how I do this.'),
  call('AskUserQuestion', {}, 'Answered.', { decision: { subject: 'question', outcome: 'answered', questions: [
    { header: 'Approach', question: questions[0].question, options: ['Send again', 'Ask the server first'], answer: 'Send again' },
    { header: 'Checks', question: questions[1].question, multi_select: true, options: ['cargo test', 'Clippy', 'Format'], answer: 'cargo test, Clippy' }] } }),
  says('Here is the plan based on that.'),
  call('ExitPlanMode', { plan: PLAN }, 'Approved.', { decision: { subject: 'plan', outcome: 'allowed' } }),
  call('Bash', { command: 'cargo test --workspace' }, '412 passed', { took: 52, decision: { subject: 'approval', outcome: 'allowed' } }),
  call('Bash', { command: 'git push --force-with-lease origin upload-store' }, 'Denied.', { decision: { subject: 'approval', outcome: 'denied', note: 'Open a pull request instead, do not push over the branch.' } }),
  says('Understood. The branch stays as it is, and I opened a pull request with the change.'),
];

const steps = (done) => ['Read the queue and its callers', 'Write a failing test', 'Carry on from the last chunk', 'Run the full suite'].map((content, i) => ({ content, status: i < done ? 'completed' : i === done ? 'in_progress' : 'pending' }));

const FLEET = '[fleet] Worker finished:\n- Upload queue review (session:worker-1, cwd /home/dev/acme/uploader) — last reply: Reviewed the queue. Two follow-ups noted.\n- Docs pass (session:worker-2, cwd /home/dev/acme/docs) — FAILED: Credit balance is too low\n\nStructured result — Upload queue review (session:worker-1):\n{"commit":"abc1234","checksRun":["cargo test"]}\n\nReview each result.';
const FLEET_ONE = '[fleet] Worker finished:\n- Upload queue review (session:worker-1, cwd /home/dev/acme/uploader) — last reply: Reviewed the queue. Two follow-ups noted.\n\nReview each result.';
const PR = '[pull request] Updates on acme/uploader #12 https://github.com/acme/uploader/pull/12 (3 new):\n\n- CI failed on 4f2a9c1d: 2 of 5 checks (event ci-failed)\n  > CI / build (linux) https://github.com/acme/uploader/actions/runs/1/job/2\n\n- Approved by rev (event approved)\n\n- src/queue.rs:88 (thread T1)\n  sam:\n  > Can this wait for the wake instead of polling?\n\nLook into the failed checks.';
const TICKET = '[ticket] Updates on UP-7 Uploads stop after sleep https://acme.atlassian.net/browse/UP-7 (2 new):\n\n- Status changed from In Progress to Done by lead (event ticket-done)\n\n- New comment (event comment)\n  Ada:\n  > Works on my machine now, thanks.\n\nThis is information from the issue tracker, written by whoever can edit the ticket.';

// What the chat itself says was made (contracts/schemas/chat-item.schema.json).
const made = (kind, id, open, target, more = {}) => ({ kind, id, link: { open, target }, by: { who: 'agent' }, via: 'hub', ...more });
const boardMade = (title, summary, revision = 1, id = '0123456789abcdef0123456789abcdef') => made('board', id, 'board', id, { title, summary, revision });
const pullMade = (number, action, title, repo = 'acme/uploader') => made('pull_request', `github.com/${repo}#${number}`, 'url', `https://github.com/${repo}/pull/${number}`, { repo, number, action, ...(title ? { title } : {}) });
const ticketMade = (key, title, action = 'attached') => made('ticket', `acme.atlassian.net/${key}`, 'url', `https://acme.atlassian.net/browse/${key}`, { key, action, by: { who: 'user' }, ...(title ? { title } : {}) });
const agentMade = (id, label, provider) => made('agent', id, 'session', id, { label, provider });
const fileMade = (file, change, { via = 'tool', shared, more, old, id, after = 0 } = {}) => ({ ...made('file', `${CWD}/${file}`, 'file', `${CWD}/${file}`, { path: `${CWD}/${file}`, change, ...(old ? { old_path: `${CWD}/${old}` } : {}), ...(shared ? { shared } : {}), ...(more ? { more } : {}) }), via, by: { who: 'agent', ...(id ? { tool_use_id: id } : {}) }, after });
/** A call and, right behind its result, what it changed. */
const changes = ([use, result], ...files) => [use, result, ...files.map(([file, change, more]) => fileMade(file, change, { ...more, id: use.id }))];
const edits = () => [
  changes(call('Edit', { file_path: `${CWD}/src/queue.rs`, old_string: '    self.next = 0;', new_string: '    self.next = self.finished + 1;\n    self.wake.notify_one();' }, 'Updated.'), ['src/queue.rs', 'modified']),
  call('Edit', { file_path: `${CWD}/src/store.rs`, old_string: 'nope', new_string: 'x' }, 'String to replace not found.', { is_error: true }),
  changes(call('Write', { file_path: `${CWD}/tests/sleep.rs`, content: '#[test]\nfn carries_on_after_a_sleep() {\n    assert_eq!(queue.next(), 4);\n}\n' }, 'Written.'), ['tests/sleep.rs', 'added']),
  call('Bash', { command: 'cargo test --test sleep' }, 'test result: ok. 1 passed', { took: 48 }),
];
const byCommand = (shared) => fileMade('Cargo.lock', 'modified', { via: 'folder', shared });
/** Files of tools and of a command; then a turn whose folder was looked at
 *  only when the next message was there, with other agents at work. */
const filesTalk = () => talk(20, you('Uploads stop after my laptop sleeps. Can you fix that?'), edits(), says(REPLY), byCommand(false),
  you('Call it upload_queue, and update the fixtures', { after: 90 }), changes(call('apply_patch', { path: `${CWD}/src/queue.rs`, changes: [{ path: `${CWD}/src/queue.rs`, kind: { type: 'update', move_path: `${CWD}/src/upload_queue.rs` }, diff: '@@ -1 +1 @@\n-mod queue;\n+mod upload_queue;\n\n\nMoved to: src/upload_queue.rs' }] }, 'completed'), ['src/upload_queue.rs', 'renamed', { old: 'src/queue.rs' }]),
  call('Bash', { command: './scripts/fixtures.sh' }, 'wrote 104 files', { took: 20 }), says('Renamed, and the fixtures are new.'), you('Thanks!', { after: 30 }),
  fileMade('tests/fixtures/old-format.json', 'deleted', { via: 'folder', shared: true, after: -30 }), fileMade('tests/fixtures/a-long-name-for-the-sleep-and-wake-case-of-the-queue.json', 'added', { via: 'folder', shared: true, more: 101 }), says('You are welcome.', { after: 40 }));
const errorMade = (message, scope = 'turn') => says(`⚠️ Error: ${message}\n`, { message_id: undefined, error: { id: `e${++n}`, scope, message, by: { who: 'agent' } } });
const LONG_TITLE = 'Carry uploads over a sleep: remember the last finished chunk in the upload store, and migrate_every_upload_that_was_started_by_an_older_version_first';
/** One turn with one of each, and a mentioned pull request, which has none. */
const madeTurn = () => talk(12, you('Uploads stop after my laptop sleeps (UP-7). Fix it, and show me how the options compare.'), ticketMade('UP-7', 'Uploads stop after sleep'),
  work(), pullMade(9, 'mentioned'), call('mcp__workspacer__publish_board', { summary: 'Three ways to carry on after a sleep' }, 'published version 1\nid: 0123456789abcdef0123456789abcdef\ntitle: Upload options\n'),
  boardMade('Upload options', 'Three ways to carry on after a sleep, with what each costs'), agentMade('worker-1', 'Upload queue review', 'codex'), errorMade('the review took too long to start', 'session'),
  pullMade(12, 'created', 'Carry uploads over a sleep'), says(REPLY));

/** A conversation that shows most things at once, for themes and widths. */
const mixed = () => talk(42,
  you('Uploads stop after my laptop sleeps. Can you fix that?'), work(), says(REPLY),
  you('Great. How do the other options compare?', { after: 300 }), says('Two are left:\n\n| Option | Time | Risk |\n|:--|--:|:-:|\n| New queue | 4 days | Medium |\n| Hosted | 2 days | High |\n\nBoth change `resume_chunk` again, so I would [wait](https://example.com).', { after: 20 }),
  you('Ok, leave it', { after: 90 }), says('Left as it is.', { after: 8 }));

const juno = { label: 'Juno', lookout: true };
const junoTalk = () => talk(30, you('How did the upload fix go?', { message_id: 'j1' }), says('Merged. Failed uploads now carry on, and all checks passed.', { message_id: 'j2' }),
  you('Great, thanks!', { message_id: 'j3', after: 200 }), call('mcp__workspacer__react', {}, '{"ok":true}'),
  you('What else needs me today?', { message_id: 'j4', after: 300 }), says('Two things:\n\n- The **billing export** is ready to review.\n- The release notes need a title.', { message_id: 'j5' }));
const working = { mode: 'responding', ambientState: 'streaming' };

/** Minutes from `clock` on the local day `days` ago until now. */
const since = (days, clock) => {
  const [h, m] = clock.split(':').map(Number), at = new Date();
  at.setDate(at.getDate() - days);
  at.setHours(h, m, 0, 0);
  return (Date.now() - at) / 60000;
};
const SUITE = '[fleet] Worker finished:\n- Full suite overnight (session:worker-1, cwd /home/dev/acme/uploader) — last reply: 1204 passed, 2 failed, 1 skipped.\n\nReview each result.';
/** Asked in the evening, and answered while you slept. */
const overnight = () => [
  ...talk(since(1, '17:42'), you('The upload fix is merged. Can you run the full suite overnight and write up what fails?'),
    says('A worker is on it. I will read what it finds and write it up for you.', { after: 8 }),
    you('Leave the flaky network test out, we know about that one', { after: 95 }), says('Told it. It will be listed as skipped.', { after: 6 })),
  ...talk(Math.min(since(0, '00:05'), 190), you(SUITE),
    says('The suite is done: 1204 passed, 2 failed, 1 skipped.\n\nBoth failures share one cause. The tests waited **one tick** after a wake, and it now takes two. That is a change in the tests, not in the queue.\n\nThe write-up is in `docs/suite.md`. Shall I change the two tests?', { after: 70 })),
];
const daysOf = () => [
  ...talk(since(3, '15:10'), you('Uploads stop after my laptop sleeps. Can you fix that?'), work(), says(REPLY)),
  ...talk(since(1, '09:24'), you('Did it hold overnight?'), says('Yes. 214 uploads, and none of them stopped.', { after: 9 })),
  ...talk(12, you('Ship it'), says('Shipped in 2.4.1. The release notes are up.', { after: 40 })),
];
/** Watched up to the second reply, then left it to get on with the rest. */
const whileAway = () => talk(64, you('Move the settings page to the new form fields. Keep every label as it is.'), says('Starting with the fields that are used the most.'),
  call('Grep', { pattern: 'LegacyField', path: 'src' }, '31 matches'), says('There are 31 places. I will do them page by page and check each one.', { after: 30 }),
  call('Edit', { file_path: `${CWD}/src/settings.tsx`, old_string: 'LegacyField', new_string: 'Field' }, 'Updated.', { after: 900 }),
  you(FLEET_ONE, { after: 300 }), says('The review came back with two notes, both about spacing. I am fixing them now.', { after: 40 }),
  call('Bash', { command: 'bun test' }, '88 pass', { took: 30 }),
  says('All 31 places are moved:\n\n- **Profile** and **Billing** look the same as before\n- **Notifications** had two different switches, and now uses one\n- No label changed\n\nOne question for you: the old field also trimmed spaces. Should the new one do that too?', { after: 420 }));

export const STATES = [
  // ── my messages ──
  { id: 'you-short', group: 'My messages', title: 'One word', items: talk(12, you('Continue'), says('Carrying on with the queue.'), you('Thanks', { after: 60 }), says('You are welcome.')) },
  { id: 'you-long', group: 'My messages', title: 'Long', items: talk(12, you(LONG), says('On it. I will start with the queue.')) },
  { id: 'you-lines', group: 'My messages', title: 'Several lines', items: talk(12, you('Before you start:\n\n1. Keep the old format readable\n2. Do not touch the API\n\nThen open a pull request.'), says('Understood.')) },
  { id: 'you-code', group: 'My messages', title: 'Code', items: talk(12, you('It fails here:\n\n```\nthread \'main\' panicked at src/queue.rs:88:9:\n  chunk 4 was sent twice <expected 5>\n```\nWhat does **that** mean?'), says('The server already had chunk 4.')) },
  { id: 'you-files', group: 'My messages', title: 'Images and files', items: talk(12, you(`[Image: ${CWD}/shots/progress.png] The bar stops here`), says('I see it: 60%, and the queue is empty.'), you(`[File: ${CWD}/logs/upload.log] [PDF: ${CWD}/spec/chunks.pdf] These may help`, { after: 60 }), says('Both read.')), native: { settle: 9 } },
  { id: 'you-several', group: 'My messages', title: 'Several in a row', items: talk(12, you('Wait'), you('Use the other branch', { after: 5 }), you('The one called upload-store, it has the new format and the tests already', { after: 9 }), says('Switched to `upload-store`.')) },
  { id: 'you-steered', group: 'My messages', title: 'Steered into a running turn', row: working, reply: 'ok', items: talk(1, you('Fix the upload queue'), says('Reading the queue.'), call('Read', { file_path: `${CWD}/src/queue.rs` }, '…')), native: { send: 'Also check the docs' }, phone: { send: 'Also check the docs' } },
  { id: 'you-queued', group: 'My messages', title: 'Queued until the turn ends', row: { ...working, queuedMessages: [{ id: 'q1', text: 'Then update the docs', createdAt: Date.now() }], queuePaused: false }, items: talk(1, you('Fix the upload queue'), says('Reading the queue.')), phone: false },
  { id: 'you-sending', group: 'My messages', title: 'Still sending', reply: 'hold', items: talk(12, you('Fix the upload queue'), says(REPLY)), native: { send: 'Now the docs' }, phone: { send: 'Now the docs' } },
  { id: 'you-failed', group: 'My messages', title: 'Failed to send', reply: 'fail', items: talk(12, you('Fix the upload queue'), says(REPLY)), native: { send: 'Now the docs' }, phone: { send: 'Now the docs' } },
  { id: 'you-quote', group: 'My messages', title: 'Quoting a reply, and a command', items: talk(12, says('I can remove the old progress file if nobody reads it.'), you('> I can remove the old progress file if nobody reads it.\n\nNobody does. Remove it.'), says('Removed.'), { kind: 'slash_command', name: 'cost', after: 40 }, { kind: 'command_output', output: 'Session cost: $0.42\nDuration: 12m', after: 1 }) },
  { id: 'you-hover', group: 'My messages', title: 'Pointer over a message', phone: false, items: talk(12, you('Fix the upload queue', { uuid: uuid(1) }), says('Fixed.'), you('Now the docs please, and mention the new test', { uuid: uuid(2), after: 60 }), says('Done.')), native: { hover: 'mention' } },

  // ── replies ──
  { id: 'reply-short', group: 'Agent replies', title: 'Short', items: talk(12, you('Is the queue fixed?'), says('Yes. It carries on from the last finished chunk.')) },
  { id: 'reply-long', group: 'Agent replies', title: 'Long, with headings, lists and links', items: talk(12, you('What was wrong?'), says(LONG_REPLY)), native: { height: 1060 } , phone: { height: 1180 } },
  { id: 'reply-table', group: 'Agent replies', title: 'Table', items: talk(12, you('What are the options?'), says(TABLE)) },
  { id: 'reply-code', group: 'Agent replies', title: 'Code', items: talk(12, you('Show me the change'), says(CODE)) },
  { id: 'reply-card', group: 'Agent replies', title: 'Response card', items: talk(12, you('Is it ready to release?'), says(`All checks are in.\n\n\`\`\`wks-html-card\n${card}\n\`\`\``)) },
  { id: 'reply-error', group: 'Agent replies', title: 'Error', items: talk(12, you('Run the suite'), call('Bash', { command: 'cargo test --workspace' }, 'error[E0308]: mismatched types\n --> src/queue.rs:91:9', { is_error: true }), says('⚠️ Error: the server is overloaded. Try again in a moment.')) },
  { id: 'reply-limit', group: 'Agent replies', title: 'Usage limit', items: talk(12, you('Carry on'), says('You\'ve hit your weekly limit · resets Oct 9, 10am')) },
  { id: 'reply-stream', group: 'Agent replies', title: 'Still streaming', row: working, stream: ' and carries on from the last finished chunk', items: talk(1, you('What does the queue do now?'), says('After a wake the queue looks up the upload')) },

  // ── simplified chat ──
  { id: 'simple-folded', group: 'Simplified chat', title: 'On, work folded', items: talk(12, turn()) },
  { id: 'simple-open', group: 'Simplified chat', title: 'On, work opened', items: talk(12, turn()), native: { click: ['Worked'], height: 960 }, phone: { tap: ['.workline button'], full: true } },
  { id: 'simple-working', group: 'Simplified chat', title: 'On, still working', row: working, items: talk(1, you('Uploads stop after my laptop sleeps. Can you fix that?'), work().slice(0, 3), call('Bash', { command: 'cargo test' }, '', { running: true })) },
  { id: 'simple-plain', group: 'Simplified chat', title: 'On, plain replies with a time', items: talk(12, you('Is it merged?'), says('Yes, an hour ago.', { after: 8 }), you('And the docs?', { after: 90 }), says('Not yet. They are next.', { after: 5 })) },
  { id: 'simple-off', group: 'Simplified chat', title: 'Off', simple: false, items: talk(12, turn()), native: { height: 960 } },

  // ── work ──
  { id: 'work-tool', group: 'Tools, thinking, plans', title: 'One tool call opened', simple: false, items: talk(12, you('Run the new test'), call('Bash', { command: 'cargo test --test sleep', description: 'Run the new test' }, 'running 1 test\ntest carries_on_after_a_sleep ... ok\n\ntest result: ok. 1 passed', { took: 48 }), says('It passes.')), native: { click: ['cargo'] }, phone: { tap: ['.workrow', '.toolrow'] } },
  { id: 'work-running', group: 'Tools, thinking, plans', title: 'Tools running and failed', simple: false, row: working, items: talk(1, you('Run the suite'), call('Read', { file_path: `${CWD}/Cargo.toml` }), call('Bash', { command: 'cargo clippy' }, 'error: unused variable `chunk`', { is_error: true }), call('Bash', { command: 'cargo test' }, '', { running: true })) },
  { id: 'work-thinking', group: 'Tools, thinking, plans', title: 'Thinking', simple: false, phone: false, items: talk(12, you('Why does it stop?'), think('**Looking at the wake path**\n\nThe queue sets its place to zero on a wake, so the next chunk is a repeat.', 2), says('It starts over after a wake.', { after: 9 }), you('Always?', { after: 60 }), think('Checking whether the first chunk is a special case.', 2), says('Unless nothing was sent yet.', { after: 6 })), native: { click: ['Thought'] } },
  { id: 'work-plan', group: 'Tools, thinking, plans', title: 'Task list', simple: false, row: working, items: talk(1, you('Fix the upload queue'), { kind: 'plan', steps: steps(1) }, call('Read', { file_path: `${CWD}/src/queue.rs` }), { kind: 'plan', steps: steps(2) }, says('The test fails as expected. Now the fix.')) },
  { id: 'work-agents', group: 'Tools, thinking, plans', title: 'Sub-agents', simple: false, items: talk(3, you('Get the queue reviewed'), call('Agent', { description: 'Review the queue', prompt: 'Read src/queue.rs and its tests. Report anything that can lose a chunk. Do not edit files.' }, '', { running: true, id: 'agent-1' }).map((x) => ({ ...x, id: 'agent-1' })), call('mcp__workspacer__spawn_agent', { message: 'Update the upload guide', label: 'Docs pass' }, '{"sessionId":"worker-2","messageQueued":true}')),
    row: { ...working, subagents: [{ id: 'sub-1', toolUseId: 'agent-1', type: 'Explore', description: 'Review the queue', status: 'running', model: 'claude-haiku-4-5', startedAt: Date.now() - 90000, toolCalls: 4, tokens: 12400, lastToolName: 'Read', lastToolSummary: 'src/queue.rs' }] } },
  { id: 'workflow-agents', group: 'Tools, thinking, plans', title: 'A workflow with its agents', simple: false, items: talk(3, you('Review the change from every side.'), says('I started a review.'), call('Workflow', { name: 'review-changes' }, 'Workflow launched in background. Task ID: w1\nRun ID: wf_3f1c-a1\nYou will be told when it is done.')),
    row: { ...working, workflowAgents: [['run-1', 'review:queue', 'Review', 41], ['run-2', 'review:store', 'Review', 63], ['run-3', 'verify', 'Verify', 0]].map(([id, description, workflowPhase, took], i) => ({ id, type: 'workflow-subagent', description, workflowPhase, workflowRun: 'wf_3f1c-a1', status: took ? 'complete' : 'running', model: 'claude-haiku-4-5', startedAt: Date.now() - 90000 + i * 1000, ...(took ? { completedAt: Date.now() - 90000 + took * 1000 } : {}), toolCalls: 4, tokens: 12400, lastToolName: 'Read', lastToolSummary: 'src/queue.rs' })) } },
  { id: 'work-files', group: 'Tools, thinking, plans', title: 'File changes opened', items: talk(12, turn()), native: { click: ['files changed'] } },

  // ── decisions ──
  { id: 'ask-questions', group: 'Questions, plans, permissions', title: 'Questions waiting', row: { mode: 'question', ambientState: 'waiting_question', pendingRequestId: 'q1', pendingQuestions: questions }, items: talk(2, you('Fix the upload queue'), says('Two things decide how I do this.')), native: { height: 960 } },
  { id: 'ask-plan', group: 'Questions, plans, permissions', title: 'Plan waiting', row: { mode: 'approval', ambientState: 'waiting_approval', pendingRequestId: 'p1', pendingApproval: { toolName: 'ExitPlanMode', toolInput: { plan: PLAN } } }, items: talk(2, you('Fix the upload queue'), says('Here is what I would do.')) },
  { id: 'ask-permission', group: 'Questions, plans, permissions', title: 'Permission waiting', row: { mode: 'approval', ambientState: 'waiting_approval', pendingRequestId: 'a1', pendingApproval: { toolName: 'Bash', toolInput: { command: 'cargo test --workspace', description: 'Run the full suite' } } }, items: talk(2, you('Fix the upload queue'), says('The fix is in. I want to run the full suite.')) },
  { id: 'settled', group: 'Questions, plans, permissions', title: 'Answered, approved and denied with a note', items: talk(12, decided()) , native: { height: 960 } },
  { id: 'settled-off', group: 'Questions, plans, permissions', title: 'The same with Simplified chat off', simple: false, items: talk(12, decided()), native: { height: 1060 } },
  { id: 'settled-open', group: 'Questions, plans, permissions', title: 'Receipt opened', items: talk(12, decided()), native: { click: ['Show questions'], height: 1060 }, phone: { tap: ['.receipt button.h'] } },

  // ── reactions ──
  { id: 'react', group: 'Reactions', title: 'From Juno and from you', row: juno, reactions: [{ message_id: 'j3', by: 'agent', emoji: '👍' }, { message_id: 'j2', by: 'user', emoji: '❤️' }], items: junoTalk() },
  { id: 'react-picker', group: 'Reactions', title: 'The picker', row: juno, reactions: [{ message_id: 'j3', by: 'agent', emoji: '👍' }], items: junoTalk(), native: { react: 'Merged' }, phone: { tap: ['[data-react-pick="j2"]'] } },

  // ── the rest ──
  { id: 'other-fleet', group: 'Cards and markers', title: 'From other agents', items: talk(12, you('Get the queue and the docs reviewed'), says('Two agents are on it.'), you(FLEET, { after: 200 }), says('The review is in. The docs pass ran out of credit.'), you(FLEET_ONE, { after: 100 }), says('Noted.')), native: { height: 1060 } },
  { id: 'other-agent', group: 'Cards and markers', title: 'A message from Juno', row: { label: 'Uploads after sleep' }, items: talk(12, you('Uploads stop after my laptop sleeps. Can you fix that?'), says(REPLY), you('[fleet] session:juno-1 (Juno, the user\'s assistant) says:\nThe release goes out at five. Please run the full suite once more and open the pull request when it is green.', { after: 200 }), says('The suite is green, and the pull request is open.', { after: 90 })) },
  { id: 'other-links', group: 'Cards and markers', title: 'From a pull request and a ticket', items: talk(12, you(PR), says('Looking at the build first.'), you(TICKET, { after: 100 }), says('The ticket is done.')), native: { height: 1160 } },
  { id: 'made-board', group: 'Cards and markers', title: 'A board', items: talk(12, you('Show me how the options compare'), boardMade('Upload options', 'Three ways to carry on after a sleep, with what each costs', 2), says('The board has them side by side.'), boardMade(LONG_TITLE, '', 1, 'f'.repeat(32))) },
  { id: 'made-pull', group: 'Cards and markers', title: 'Pull requests', items: talk(12, you('Open a pull request'), pullMade(12, 'created', 'Carry uploads over a sleep'), says('It is open.'), pullMade(4101, 'created', LONG_TITLE, 'a-much-longer-organisation-name/uploader-service-and-its-tools'), pullMade(9, 'attached')) },
  { id: 'made-ticket', group: 'Cards and markers', title: 'Tickets', items: talk(12, you('This is the ticket'), ticketMade('UP-7', 'Uploads stop after sleep'), says('I have read it.'), ticketMade('UP-8', LONG_TITLE), ticketMade('UP-9')) },
  { id: 'made-agent', group: 'Cards and markers', title: 'Agents', workers: true, items: talk(12, you('Get the queue and the docs reviewed'), agentMade('worker-1', 'Upload queue review', 'codex'), agentMade('long-gone', 'Check the release notes', 'codex'),
    call('mcp__workspacer__spawn_agent', { label: 'Docs pass', prompt: 'Read docs/ and fix what the upload change made wrong.' }, '{"sessionId":"worker-2"}'), agentMade('worker-2', 'Docs pass', 'claude'), says('Three agents are on it.')) },
  { id: 'made-error', group: 'Cards and markers', title: 'Errors that say what they are', items: talk(12, you('Run the suite'), call('Bash', { command: 'cargo test --workspace' }, '412 passed'), errorMade('The server is overloaded. Try again in a moment.'),
    you('Again', { after: 60 }), errorMade('Could not save the settings of this session: /home/dev/acme/uploader/.config/a-very-long-file-name-without-any-place-to-break-it.json is read-only', 'session'), says('The suite passed.')) },
  ...['dark', 'light'].flatMap((theme) => [['', 'The files turns changed'], ['-list', 'The files of a turn, opened', 0], ['-list-shared', 'The files of a turn with other agents, opened', 1]].map(([id, title, nth]) => (
    { id: `made-files${id}-${theme}`, group: 'Cards and markers', title: `${title}, ${theme}`, theme, items: filesTalk(), phone: nth === undefined ? {} : { tap: [`.files >> nth=${nth}`] } }))),
  ...['dark', 'light'].flatMap((theme) => [['', {}], ['-list', { tap: ['.files'] }]].map(([id, phone]) => ({ id: `made-files-recorded${id}-${theme}`, group: 'Cards and markers', title: `The files of a recorded turn, ${theme}`, theme, phone,
    items: talk(20, you('Uploads stop after my laptop sleeps. Can you fix that?'), edits(), says(REPLY), byCommand(false)), recorded: [{ ago: 1194, files: [['Cargo.lock', 'modified', 4, 2], ['src/queue.rs', 'modified', 2, 1], ['tests/sleep.rs', 'added', 4, 0]].map(([path, status, insertions, deletions]) => ({ path, status, insertions, deletions })) }] }))),
  { id: 'made-files-older', group: 'Cards and markers', title: 'The files of a turn from before the chat had them', items: talk(12, turn()), phone: { tap: ['.files'] },
    changed: { more: 0, files: [{ path: `${CWD}/src/queue.rs`, change: 'modified', via: 'tool' }, { path: `${CWD}/tests/sleep.rs`, change: 'added', via: 'tool' }, { path: `${CWD}/Cargo.toml`, change: 'modified', via: 'tool' }] } },
  ...[['dark', 'dark'], ['light', 'light'], ['off', 'Simplified chat off']].map(([id, title]) => ({ id: `made-turn-${id}`, group: 'Cards and markers', title: `A turn with one of each, ${title}`, workers: true, simple: id !== 'off', theme: id === 'light' ? 'light' : 'dark', items: madeTurn(), phone: { height: 1100 } })),
  { id: 'other-switch', group: 'Cards and markers', title: 'Model switch, compaction and a notice', items: talk(40, you('Fix the upload queue'), says(REPLY), { kind: 'model_switch', model: 'claude-opus-5-6', effort: 'high', after: 30 }, you('Now the docs', { after: 40 }), says('Done.'), { kind: 'compaction', trigger: 'auto', pre_tokens: 182000, post_tokens: 24000, after: 60 }, { kind: 'assistant_text', notice: true, text: 'The connection to the model was lost and came back. Nothing was missed.', after: 10 }, you('And the changelog', { after: 60 }), says('Added.')), native: { height: 1000 } },
  { id: 'other-days', group: 'Cards and markers', title: 'Over several days', items: [...talk(2 * 1440 + 60, you('Fix the upload queue'), says(REPLY)), ...talk(1440 + 30, you('Did it hold overnight?'), says('Yes. No upload stopped.')), ...talk(12, you('Ship it'), says('Shipped.'))] },
  // Where a day and the unseen messages start.
  ...[['dark', 'dark'], ['light', 'light'], ['gruvbox', 'Gruvbox'], ['custom', 'a custom theme']].flatMap(([theme, title]) => [
    { id: `line-days-${theme}`, title: `Days, ${title}`, items: daysOf(), seen: 60, row: { label: 'Uploads after sleep' } },
    { id: `line-new-${theme}`, title: `Unseen, ${title}`, items: whileAway(), seen: 3500, row: { label: 'Settings form fields' } },
    { id: `line-both-${theme}`, title: `A day and unseen in one, ${title}`, items: overnight(), seen: since(1, '18:30') * 60, row: { label: 'Overnight suite' } },
  ].map((s) => ({ group: 'Days and unseen messages', theme, native: { width: 1180, height: 820 }, ...(theme === 'custom' ? { phone: false } : {}), ...s }))),
  { id: 'line-land', group: 'Days and unseen messages', title: 'Opened at the unseen line', seen: 60 * 60, row: { label: 'Upload queue review' }, native: { height: 700 },
    items: [...talk(200, ...Array.from({ length: 8 }, (_, i) => [you(`Check step ${i + 1}`, { after: 200 }), says(`Step ${i + 1} holds.`)])), ...talk(50, says('The first half is done.'), says(LONG_REPLY, { after: 300 }), says('The second half is done too.', { after: 300 }))] },
  { id: 'other-empty', group: 'Cards and markers', title: 'Empty chat', items: [] },
  { id: 'other-older', group: 'Cards and markers', title: 'Loading older messages', older: 'hold', items: talk(300, ...Array.from({ length: 160 }, (_, i) => [you(`Step ${i + 1}: check the queue`, { after: 20 }), says(`Step ${i + 1} holds.`)]).flat()), native: { top: true }, phone: { top: true } },

  // ── themes and sizes ──
  ...[['dark', 'Dark'], ['light', 'Light'], ['custom', 'Custom theme, crisp corners'], ['nord', 'Nord'], ['tokyo-night', 'Tokyo Night'], ['catppuccin', 'Catppuccin'], ['gruvbox', 'Gruvbox'], ['everforest', 'Everforest'], ['catppuccin-latte', 'Catppuccin Latte']]
    .map(([theme, title]) => ({ id: `theme-${theme}`, group: 'Themes', title, theme, items: mixed(), native: { height: 960 }, ...(theme === 'custom' ? { phone: false } : {}) })),
  { id: 'size-narrow', group: 'Sizes', title: 'Narrow window', items: mixed(), native: { width: 720, height: 960 }, phone: { width: 320 } },
  { id: 'size-wide', group: 'Sizes', title: 'Wide window', items: mixed(), native: { width: 1680, height: 960 }, phone: { width: 1024, height: 900 } },
  { id: 'size-text', group: 'Sizes', title: 'Largest text', items: mixed(), text: 20, native: { height: 1160 } },
];

/** `ago` seconds → timestamps from `now`. */
export const stamped = (items, now) => items.map(({ ago, ...item }) => ({ ...item, timestamp: new Date(now - ago * 1000).toISOString() }));
export { CWD };
