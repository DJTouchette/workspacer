# Review of the chat bug batch, `f89e43df9`

Independent check, 1 January 2027. Nothing in the product was changed.

- **Batch**: `f89e43df9` (head of `claude/backup-fixes`). **Main**: `a40525226`, the
  commit before the batch; its code equals `origin/main` `27cf9aa59` (merge of #226).
- Both were built here (Linux, debug) and driven with the real Copilot 1.0.129, OpenCode
  1.19.6, Pi 1.12.0 and Codex 0.180.0 against the local fake model. `agy` is a stand-in.
- "Main: same" means I ran it on main too, unless it says "by reading".
- Commands run in this directory, with `COV_BIN` at the build (see `README.md`).

## Must fix

### 1. Juno still cannot resume a stopped Copilot (O4)
The changelog says she can.

1. Start a Copilot session, let a turn finish, stop it.
2. Ask Juno to resume it (`lookout.resume`).
3. `could not resume …: daemon returned 409 Conflict: require_resume needs a resume and no fork`.

- Script: `COV_JUNO=codex juno_threads.py copilot` (stopped, and stopped + restarted).
- Cause: `hub-rs/src/services/launch/spawn_plan.rs:484` passes `resume` on only for claude,
  codex, antigravity and acp. `agent_spawn.rs:1469` adds `require_resume`, and
  `claudemon/src/daemon/spawn.rs:867` refuses the pair.
- Main: refused too, with a clearer message ("copilot cannot resume a conversation").
- Resuming a Copilot works in the native app, the terminal app and all three web pages.

### 2. Pi in its terminal: a turn at its token limit still counts as finished
This is every ordinary Pi session; only managers and supervisors run Pi without a terminal.

1. Start Pi, then `workspacer send --wait <id>` a prompt whose answer stops with `length`.
2. Exit code 0, outcome `finished` for good, nothing in the chat.

- Script: `review_limits.py pi length`.
- Cause: the real Pi 1.12.0 writes a `context_edit` line right after every `length` stop and
  then rests. `claudemon/src/providers/pi.rs` (about line 918) reads that line as "taken back
  to try again". The unit test `a_turn_in_a_terminal_fails_once_pi_is_quiet_after_a_bad_end`
  expects exactly this, so it guards the bug.
- Main: same. Pi without a terminal is right on the batch (and wrong on main).

### 3. Pi in its terminal: a failing first turn is never reported
1. Start Pi with a first prompt that the model refuses at once (400 or 401, such as a wrong key).
2. The session stays `finished`; the chat shows no error.

- Script: `review_pi_first.py`. First turns: 3 of 4 stay finished. Later turns: 4 of 4 fail as
  they should, after about 30 s. A first turn stopped by the content filter is missed too.
- Cause: Pi creates its file with the first answer, and the first read counts as `history`.
- Main: all 8 finished.
- Related: in those 30 s the row says `finished`, so `send --wait` exits 0 after 0.5 to 4 s
  with an empty or cut reply. Same exit code on main. The changelog names `send --wait`.

### 4. OpenCode: "failed" is overwritten by "finished" within a second
1. Send OpenCode a prompt that the model answers with an error (400).
2. The row goes `failed`, then `finished` 0.1 to 0.6 s later, and stays so.

- Script: `review_limits.py opencode error`, 3 of 3 runs. `send --wait` is a race: exit 0 twice
  and exit 1 once on the batch, and both exit codes on main.
- Cause: after `session.error` and idle, 1.19.6 sends `message.updated` for the failed answer
  and a second idle. `opencode.rs` takes the first as busy and the second as a good end.
- Main: same. Token limit, content filter, a one-off 500 and a cut tool call are right.

### 5. Searching all chats still says "nothing found" when none can be read (half of N4)
The changelog says a search is told why.

1. Stop Workspacer, make `chats.db` unopenable or damage it, start it.
2. Search all chats (`sessions.search`, or the engine's `/search`).
3. `{"results": [], "scanned": 2, "truncated": false}`, and no reason.

- Script: `store.py unopenable` and `store.py damaged`; look at the printed search reply, which
  the script does not fail on.
- Only the search inside one chat (`search/in_session.rs`) was changed.
- Main: same. Reading, finding, handoff, `logs`, transcript and the MCP reads now all say why.

### 6. `/m` deletes a draft that belongs to another chat
1. On `/m`, send a message to an ended chat.
2. While it resumes, open another chat and type something.
3. When the resume succeeds, that text is gone.

- Script: `review_pages.py`. I slowed the resume to 5 s in the page to hit it reliably.
- Cause: `mobile.html:5034` empties the shared box without checking which chat is open.
- Main: same lines, by reading. There a message to an ended chat is refused, so only a slow
  send can hit it. The batch makes it much easier, because a resume takes seconds.

## Worth fixing, less urgent

| # | What happens | Steps or script | Main |
|---|---|---|---|
| 7 | OpenCode slow after a restart in the middle of an answer: the messages you type land before the rest of that answer, which is split in two and saved so | `review_hang.py midturn` | same, and there messages also took 7 s to appear |
| 8 | Antigravity (stand-in) dies by itself: the last one or two messages answered `ok` in that instant are in no chat and no notice says so. The changelog promises one or the other. `acp/driver.rs` never uses `left_in` | `review_dying.py antigravity kill`: 4 of 16 rounds; `linger`: 2 of 4 | same: 2 of 16, 3 of 4 |
| 9 | `/m` shows "No messages yet" for an old chat that cannot be read | `web_misc.py unsaved` | same; the page's general "not saved" notice is new and works |
| 10 | `/remote`: two messages refused one after the other, only the second is back in the box (`unsent` holds one per chat) | `review_pages.py` | both lost |
| 11 | `/remote`: a second message sent while the first one resumes the chat is refused; it stays in the box | `review_pages.py` | not run |
| 12 | `/m`, Pi or OpenCode after a power cut: "No answer in time: it may have been sent", though the hub refused at once. `sendUnknown` matches "outcome is unknown" in the refusal | `web_act.py opencode resume`, `review_powercut.py opencode` | same code |
| 13 | The same suffix "outcome is unknown" is on errors of plain reads, where nothing can have happened | `store.py unopenable` | not compared |
| 14 | `chats.db` fully locked at start (readers too): chats stay unreadable after the lock goes, until a restart. Health says so; nothing is lost after the restart | `review_locked.py 12` | same |
| 15 | Stop during an OpenCode hang: the waiting messages still run afterwards, and the last outcome stays "stopped" though they were answered | `review_hang.py sendstop` | not run |
| 16 | Pi in its terminal with a cut tool call and a long wait: `send --wait` returns 0 with an empty reply while Pi works on | `review_limits.py pi callslow` | same |
| 17 | The timeline plugin page does not reconnect after a restart, so later words are missing until a reload | `web_live.py copilot` | same |

## By reading only, not run

- Copilot move: up to 96 KiB of conversation go into one `-p` argument (`session_move/host.rs:39`,
  `copilot.rs:908`). That is over the limit of a Windows command line (about 32K).
- Copilot tokens: a resume through the hub lacks `resume` (see 1), so the engine may not count
  on from the earlier total (`daemon/spawn.rs:1606`). The fake model gives Copilot no tokens.
- `send --wait` trusts a row that is behind after only 3 s (`cli/watch.rs:525`).
- The terminal app does not resume ended sessions of linked machines (`dispatch.rs:654`).
- The note "used the other summary" is lost when a move is repeated (`session_move/parts.rs:548`).
- A picked-up OpenCode that dies says "OpenCode did not start".
- Weak tests: the resume tests of `/m`, `/remote` and the terminal app use a fake Pi, which the real
  hub refuses to start; the Copilot engine test fills in `resume` itself, so it misses 1;
  `an_opencode_that_hangs_half_way…` compares only the user's messages, so it misses 7.

## What you asked for, item by item

| Item | Result |
|---|---|
| apps/native | Compiles. All tests pass, `linked_machines` and `launch` among them (see below) |
| N4 `store.py` | Unopenable and damaged: fixed except 5. Long chat (6,202 entries): whole in transcript, `logs` and handoff |
| N5 `apps_unsaved.py`, `web_misc.py unsaved` | Notices are there in every app and page; 9 is left |
| N6 `web_misc.py down opencode` | Fixed, 0 failed |
| O3 Juno summaries for ACP | Fixed |
| O4 Juno resumes Copilot | **Not fixed**, see 1 |
| O23 Copilot that forgot its chat says so | Fixed (`handoff_resume.py copilot`, 0 failed) |
| O8 message to an ended chat, `S` | Fixed for Copilot, Antigravity, ACP. No effect for Pi and OpenCode: the hub refuses to start them. The refusal is shown and the text kept |
| O9 | Fixed |
| O14 | The whole first request comes along. Search finds only the first 4,000 characters of an entry, as before |
| O15 | No failure about a missing linked machine in `linked_reads.py`. 22 others: the known `hub:b` history query (O1), refused Pi and OpenCode resumes, and OpenCode reads after one turn that was cut |
| O11 `handoff_plan.py` | Copilot, OpenCode, Antigravity, `mine`: 0 failed. ACP 21 failed, the same on main: no plan arrived at all, so nothing was tested. Pi has no plan tool |
| O16 `apps_same_id.py` | Fixed for Pi, Copilot, OpenCode and ACP. The native failures of the script were its own: the page moves when a call opens |
| O18 `web_act.py <p> delete` | Fixed, 0 failed for all five |
| O19 `web_live.py copilot` | No more repeated words; 17 is left. Its other failures ("Took 1s" for 12 s, next page's scroll position) are on main too |

## Tried to break

- **OpenCode that hangs after a restart**: up in about 3.2 s. Each message in the chat in under
  0.2 s, sent once, shown once. Stop is accepted at once and its server is gone in 2.1 s. See 7, 15.
- **`send --wait` under load** (5 busy processes on 4 cores): 18 OpenCode and 24 Pi sends, 0 wrong.
- **Held messages in the terminal app**: reason shown, two apps pressing `Q` together send each
  message once and in order, `Q` in the composer is a letter. 0 failed.
- **Write-locked `chats.db` at start with 12 dead agents**: up in 0.2 s, nothing lost; fully locked
  2.3 s. With 6 live agents: 0 failed.
- **Messages every 20 ms while an agent dies or is ended**: OpenCode and Pi killed, Antigravity ended:
  none lost or doubled in 4 rounds each. See 8.

## Native tests

Library 845 passed, app 1,173 passed (1 ignored), and every integration test passed. Two things to
know when you repeat it: run `projects_hub` and `rust_hub` one test per process, as CI does with
nextest (under plain `cargo test` 7 of them fail with "a claudemon runtime is already active"); and
`only_abnormal_exits_count_as_failed_starts` fails under `nohup`.
The 30 web page scripts (`check-mobile-next-assets`, `test-mobile-*`, `test-remote-chat`) pass.

## Not tested

- **Claude**, as asked. Juno ran on Codex; questions to a thread (`askFork`) need Claude to read and
  could not be tested.
  **One slip**: my first two Juno runs found the installed `claude` on the `PATH`. One request went to the
  local fake model, with a fake key and an empty home; no sign-in was there. I threw those results
  away, took it off the `PATH`, and repeated the runs.
- The real Antigravity. Juno's summaries for it fail here on both builds, because she asks `agy`
  for them and the stand-in only speaks ACP.
- Windows, macOS, release builds, real models, real accounts.
- The `cargo test` suites of hub, engine and terminal app. No CI ran them for `f89e43df9` either: its only
  check there is "Workers Builds".
- Copilot's tokens across a resume. Older CLI versions than those above.
- OpenCode's double subagent listing was left out, as asked. The red claudemon check (two Codex
  sessions on one port) is not counted.

## Scripts

New: `review_*.py`; the first lines of each say what it does. Changed: `juno_common.py` (`COV_JUNO` picks
Juno's agent), `apps_same_id.py` (opens each call in a fresh window). Start and stop OpenCode once in a
new data folder first. `COV_NO_CLAUDE=1` alone does not keep an installed `claude` from being found: take it off the `PATH`.
