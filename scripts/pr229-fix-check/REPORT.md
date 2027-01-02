# PR #229: check of the fixes for M1 to M5 and R1 to R9

Checked: `d2050ec75` (Codex) and `af91f7157` (both parts; the Codex ordering in it is the same), 2027-01-01, Linux, debug builds.
Compared with `4ef3b2c11` ("before") and `27cf9aa59` ("main").
Agents: Claude Code 2.1.358, Codex 0.180.0, OpenCode 1.19.6 from npm, in throw-away homes with a made-up key against a local fake model. No app code was changed.
Paths are under `services/claudemon/src/`. "Cause" is read from the code, not proven by a patch. Runs are on `af91f7157` unless named. Scripts are in the folders beside this file.

## Part 1: Codex

**Verdict: M1 and M2 are fixed for the reviewer's cases, and R4 and R8 too. But the rewrite brings new must-fixes: P1 to P5 are regressions.** P8 comes from the fix of R4.

### The reviewer's findings again

| | Result |
|---|---|
| M1, M2 | 60 of 60 runs right on `d2050ec75` and 32 of 32 on `af91f7157`, app and terminal. Before: 16 of 16 wrong. `graceful.py term` is not counted: a clean stop ends Codex too, and the script then misses an answer that was never given (5 of 8) |
| R4 | 3 of 3 held on each commit, but see P8 |
| R7 | Held on `d2050ec75` (2 of 2). On `af91f7157` the script fails 3 of 3: a resume with enough memory reads the file well, that clears the count, and with little memory the engine then ended twice more. If the read at the resume fails too, the file stays left out. Your decision whether that is good enough |
| R8 | Held, 3 of 3 |

### Must fix, regressions

**P1. An interrupted command stands twice after a restart.** `walks/interrupted.py stream|pty unique|turn|same 2`
- Steps: Codex runs `sleep 2; echo m-2`; interrupt it; let the command end; `kill -9` the engine at rest and start it.
- Happened: the call is there twice, for good, also after another turn. Should be: once.
- 13 of 13, and once more by a second tester. Before 0 of 6, main 0 of 3.
- Cause: the rollout has the output "aborted by user", the turn's end, then the `CommandExecution` item. `Tools::output` (session/conversation/codex_file/tools.rs:100) takes the call out of `open`, so `Tools::item` (:74) shows it anew, and `settle_turns` only looks behind the turn's end.
- The same without an interrupt when Codex writes the output row before the item in a turn with a restart: seen by chance once (there the import was wrong). Forced with `walks/late_item.py`, 1 run each: call and result twice.

**P2. A fork made while its source is in a turn gets that turn twice.** `history/midfork.py stream|pty stopres|kill|nextjoin|idle|ended nextjoin`
- Steps: Q1; Q2 with calls and a slow answer; `launch.fork` in Q2; then stop and resume the fork, or `kill -9` the engine.
- Happened: the message, calls and texts of Q2 are there a second time, for good. Should be: once.
- 30 of 30, and once more by a second tester. Before 0 of 12, main 0 of 12.
- Cause: `copy_chat` (session/conversation/import.rs:550) saves the source's `tip` without `at`. `turns_over` (turns.rs:151) then takes all that the copy has as over.

**P3. Going back puts calls that only the rollout has behind the answers.** No restart is needed. `history/backcall.py stream [far] [twice]`
- Steps: Q2 with a `view_image` of a missing file and an answer; Q3; `sessions.revert` at Q3.
- Happened: the call stands behind Q2's answer, for good, and `lastMessage` is null. With more turns between, such calls of all earlier turns go to the end of the chat. Should be: in their place, or still missing as before.
- App 12 of 12, and once more by a second tester; before 0 of 6, main 0 of 6. In a terminal 1 of 29 (script) and in random walks.
- The same cause brings M1 back after the **first** message was taken back: `settle/revert_first.py stream first`, 5 of 5; before 0 of 2, main 0 of 1.
- Cause: the saved `tip` names the end of a turn that is gone. `turns_after` finds it nowhere (codex_file.rs:703), `settle_turns` says `Part`, and `catch_up` (follow.rs:198) falls back to the old reading, which adds at the end.

**P4. A turn taken back outside Workspacer stays in the chat (Codex before 0.155).** `settle/rolled_back.py`
- Steps, with the real 0.149.0: two turns; stop; `thread/rollback` of one over `codex app-server`; one more turn; open the chat.
- Happened: Q1, Q2, Q9. Should be: Q1, Q9. 4 of 4; before 0 of 1, main 0 of 1.
- Cause: `Part::after` (codex_file.rs:572-582) starts behind the `thread_rolled_back` record, so it is never told.

**P5. Calls of one turn stand in another, with a model that counts from `call_0` in each turn.** `settle/go_on.py stream`
- Steps: "go on" is sent into a turn; the engine is killed; Codex ends; the same "go on" again outside (`codex exec resume`); open the chat.
- Happened: a call of the one turn has the result of the other, and one turn shows the other's call. 5 of 5. Before is wrong in another way (1 of 1), main is right (1 of 1). Real OpenAI ids are not touched.
- Cause: `windows_of` and `sent` (turns.rs:444, 467-472) take the text for the earlier turn's message.

**P6. Over 20,000 items since the last finished turn: the oldest rows are deleted.** `settle/huge_turn.py 10400`
- Steps: a turn of 10,400 calls, the first one only in the rollout; kill and start in the answer.
- Happened: 20,804 rows before, 20,003 after; an import has 20,806. 1 of 1 on `d2050ec75` (the same code), and below the app at 12,000 and 20,000 calls; before 0 of 1 (it has 20,807, one too many). Rare, but it deletes saved history.
- Cause: `change` (turns.rs:253-285) cuts and pushes all at once through `extend_bounded`, which drops the oldest (saving.rs:121).

### Must fix, not from the rewrite or only at the edge

**P7. Claude in the app dies in a call and is resumed: the call's result stands behind the next answer.** `others/cut_call.py stream agent|both`
- Steps: a running call; `kill -9` Claude, or Claude and the engine; resume; a turn; stop.
- Happened: "[Tool call interrupted: …]" is the last item, for good; `lastMessage` is null and `logs --last` says "has not replied". Should be: behind its call, as in an import.
- 5 of 5, and once more by a second tester. Before 2 of 2, main right (3 of 3). A terminal is right, and so is a stop by the user.
- Cause: session/conversation/file.rs:816-822: a new result goes to the chat's end.

**P8. Codex fork whose packed beginning can't be unpacked, resumed then: the fork's own earlier words are lost.** `others/fork_base.py full_resume`
- Steps: a fork with a turn of its own, its source packed, chats.db gone, the disk full where files are unpacked; resume; make room; import.
- Happened: only a notice and the new turn, for good, and the import says saved. 4 of 4; before (2 of 2) and main (1 of 1) keep the fork's own turn. Packing is off by default.
- While the source stays damaged, the fork's own words are not shown at all (500 with the reason); before they were.
- Cause: `parts()` (codex_file.rs:472) fails the whole import, and after the next turn only what follows it is read.

**P9. After a resume whose import failed, `import-chats` says it worked but the old words never come.** `others/resume_kill.py codex`, 2 of 2. It takes three deaths in the reading. Before they come, but behind the new ones (3 of 3). Same place as P8.

**P10. Results of background commands stand twice** when they end just as a turn with a restart ends. `walks/bg_twice.py stream 1 2 end`: 30 commands that end together. 5 of 12 runs in the app, 1 of 2 in a terminal; the more chat before, the likelier. Before 2 of 3; main 3 of 3, there gone after a restart. Cause: `catch_up` at the turn's end (providers/codex/prompt.rs:616) reads them from the file while their live frames still wait.

**P11. A background command that ends during an answer cuts that answer in two.** No restart. `walks/split_answer.py stream|pty`. App 2 of 2, terminal 1 of 2; `lastMessage` has only the second part. Before 2 of 2; main 2 of 2, there whole after a restart. Likely cause: pieces only join the last item (session/conversation/mod.rs:449).

### Should be fixed
- An interrupted command that still runs at the restart never gets its "aborted by user" result in the app (`walks/interrupted.py stream unique 20`, 5 of 5). Before (2 of 2) and main (1 of 1) add it.
- A user's message that only the rollout had gets no `message_id`, so a reaction to it is refused, for good (`settle/message_id.py stream`, 3 of 3; before 0 of 1, main 0 of 1). Cause: `change` never calls `name_replayed`.
- The compaction mark stands twice when a message waited behind it and the engine is killed in that turn (`settle/compact_wait.py stream later`, 3 of 3; before 1 of 1, main 0 of 1).
- chats.db can't be used and the chat has over 5,000 items: after a restart in a turn it ends in old messages (`settle/unsaved_long.py`, 1 of 1; before 1 of 1, main 0 of 1).
- A cut-off piece of an answer that Codex began again lands behind the whole one (`walks/walk.py plan plans/cut_behind.json`, 1 of 1 and a walk; before 1 of 1).
- A chat that `4ef3b2c11` left with M1 is not repaired (4 of 4). That build was never released. Users of main have no saved Codex chats, so none of them is in this case.

### What held up
- 115 random walks of 4 turns, half in a terminal, three kinds of call ids, about 1,000 planned kills and stops, equal texts and calls, steering, approvals, failed streams, dead agents. 101 had no fault. Of the other 14, five were the script's own mistakes, and the rest are P1, P10, P11, known limits and the small ones below.
- 18 random trees of forks, going back and compaction with kills: only P3 showed up. No word that was taken back came back.
- Compaction 14 of 14, subagents 8 of 8, chats.db locked or deleted in a turn 6 of 6, an update from main in a turn 12 of 12.
- Approvals, reactions, plans, questions, images, model switch, `/review`, goals, errors, hand-off: once each in app and terminal.
- Other providers with a restart in a turn: Claude (but P7), OpenCode, OpenCode over ACP, and the stand-ins for Copilot, Pi and agy, one run per case.
- The repo's own fuzz test with 200,000 new sessions: 2 differ, both the known limit (every call named `call_0`, Codex killed too). With thoughts, compactions, aborted turns, late results, torn lines and turns without an end added: clean, 2,000 sessions and more each.
- Settling is fast (optimized build): 1,000 calls 52 ms, 9,000 calls 317 ms, and other chats wait 40 ms at most. 990 calls with the real Codex: right, 143 MB. Chats on 25,800 items: 32 checks right, first read 3 to 8 s.
- Update restarts that leave agents running, 6 Codex at work each time (`main/update_restart.py`): 9 runs with 3 restarts each on `cb1d564` and as many on `af91f7157`. No Codex was stopped, every chat is its rollout. So these runs do not show the fault that `cb1d564` is for.
- Codex and Claude side by side in one folder, 25 walks: no word of the other one in any chat.
- The engine never panicked in the logs that were looked at.

### Small, and there before too
- A model that calls everything `call_0`, with one call still in the background as the next begins: the second call is missing without a restart.
- A goal's objective shows in an import as a result without a call.

### Not tested
- macOS, Windows, release builds, real accounts and models.
- Typing in the terminal while the engine is away, but for interrupts; two parallel calls with one id in one answer.
- Async questions (Codex did not offer the tool); real packing by Codex; real Copilot and Pi.
- The random walks on the older builds: only the small scripts ran there.
- CI.

## Part 2: Claude

Checked: `af91f7157`. Every script was first shown to fail on `d2050ec75`, which has no Claude fixes, but for two that hold there too.

**Verdict: M3, M4, M5, R2, R5, R6 and R9 are fixed with the npm Claude Code, in the app and in a terminal. R3 is half fixed (C1), and the fix of R2 loses an error in a small window (C2). P7 above is Claude's too.**

### The reviewer's findings again

| | Result, 3 runs of each script |
|---|---|
| M3, M5 | Held |
| M4 | Held with `27cf9aa59` and `d86be390` as the old version, app and terminal |
| R1 | After the resume all is there and in order. Left over: a left-out chat that has grown does not say that something is missing when it is only opened; the import status does (3 of 3, `d2050ec75` too) |
| R2, R6, R9 | Held. The cost falls at a `/branch` to the right sum, as it does at a `/clear` |
| R3 | App held (4 of 4). Terminal: see C1 |
| R5 | Held, 66 of 66 rounds, 42 of them queued behind a turn with Claude dead |

### Must fix

**C1. R3 in a terminal: the resume goes on in the wrong conversation.** `claude/r3_resume.py c27|d86 pty`
- Steps: old version: say 1, `/clear`, say 2. `kill -9` the engine, start the new one, Claude runs on. `/clear`, say 3, stop, resume with 4.
- Happened: 3 is shown now, and there is no second session. But Claude knows 1 and not 3, and the chat reads 2, 3, 1, 4. An import has only 1 and 4. Should be: it goes on where 3 was said.
- 8 of 8. `d2050ec75` fails too, and does not show 3 (3 of 3). Nothing leaves chats.db.
- Cause: `goes_on_in` (session/state/mod.rs:876-887) keeps the file before only if it is the session's own or the list is not empty. `claude_transcripts` (daemon/spawn.rs:966) returns nothing for an empty list.

**C3. A rewind deletes what was said in another conversation of the session.** Terminal, older than the PR. `settle/rewind_other.py`
- Steps: 1, 2, `/clear`, 3, `/resume` the first, `/rewind` to before 2, say 4.
- Happened: 3 is gone from the chat for good; its transcript and an import have it. 2 of 2; before 1 of 1, main 1 of 1.
- Cause: `go_back` (session/conversation/import.rs:716) cuts all from the message on, whichever file it is from.

### Should be fixed

**C2. The error of a failed turn is lost for good when the engine and Claude are killed right after it.** Regression from R2's fix. App. `claude/error_kill.py stream 10`
- Steps: a turn; at once a message that fails with a 400; `kill -9` both when the message is saved and the error is not (at most about 0.2 s).
- Happened: no error in the chat, also after a resume and a restart. No words are lost. 10 of 10; `d2050ec75` 0 of 9. With Claude left alive 0 of 7, in a terminal 0 of 4.
- Cause: session/conversation/stored.rs:95-101 takes the error's id away, and `lacking` (file.rs:762-767) drops an item without an id behind one that is known.

### Older, seen on the way
- A terminal stays "responding" and takes no message after an interrupt, or when a turn ended while the engine was away. The next message gets `ok: true` and had not reached Claude 20 s later. `claude/stuck.py tool|text|down`, one run each; main does it too.
- `/clear` in a terminal and both killed within 0.35 s: the resume goes on before the `/clear`. No words are lost. 3 of 24 rounds; the older builds too.
- A message 0.05 s behind a `/clear` in a resting terminal is sometimes refused with "session has ended". It is told.

### What held up
- 142 random walks (`claude/walk2.py`), half of them with an older version in between: `/clear`, `/resume`, rewinds, `/branch`, `/compact`, forks, subagents, kills, dead agents, deletes. 128 held, two are C2, and the other 12 were the script's mistakes, known limits or refusals that are told. Replayed with the corrected script, those 12 hold.
- Below the app: 12 kinds of 400 random walks over made-up transcripts equal an import (equal texts, copies, files gone and back, torn rows). With rewinds 18 of 60 differ; the one looked at is C3. In one further kind 6 of 510 lost an API error line (two files written at once, its row read half written); cause not found, perhaps C2's.
- Speed: 20 files 0.5 s, 60 files 1.7 s, 200 files 15 s, one file of 192 MB 5.3 s.

### Not tested
- `/resume` into another Workspacer session; account moves; R10 and R11.
- Taking back a turn in the app, as Claude offers only "undo files" there.
- macOS, Windows, release builds, real accounts and models, CI.

## Part 3: the fixes of these findings

Checked: `7a6f29bd3` and `10068077d` (Claude), `b00f8cf28` (Codex), `9928bfad6` (both), with the same agents and rules. The scope was narrowed meanwhile: see SCOPE.md.

**Verdict: every finding of parts 1 and 2 that is in the scope is fixed on `9928bfad6`, but it is not ready yet. Two things are to come in one more commit: S-A, which deletes saved history, and a simpler rule for sessions that an older engine cleared.**

### Fixed

| | On | Runs |
|---|---|---|
| P1 to P5, P7 to P11, C1 to C3, and the smaller ones of parts 1 and 2 | `b00f8cf28` | `recheck.sh`, 3 rounds: 162 of 162 |
| P6 | `b00f8cf28` | 1 of 1, 20,806 items, 367 MB |
| B1 to B4 | `9928bfad6` | held, `branch_rewind.py` but for the order of an import (a written limit) |
| H3 to H6, B5 | | those parts are taken out again; B5 and words in two sessions are written limits, as main has both |
| An error doubled by `/branch`, slow imports with rewinds | `9928bfad6` | 24 of 24; 200 rewinds 0.6 s (10068077d 22 s, main 0.5 s) |

### Open

**S-A. A missing middle rollout deletes all older history of a Codex chat, for good.** `settle/middle_gone.py off [stream|pty]`
- Steps: Q1 to Q3; go back before Q3; Q4, Q5; go back before Q5; Q6; `kill -9` the engine, Codex ends the turn and dies too; the second of the three files is away; start and open the chat.
- Happened: Q4, Q6. Should be: Q1, Q2, Q4, Q6. It stays so when the file is back.
- 4 of 4 on `b00f8cf28`. `cb1d564` right (2 of 2). Main shows Q1, Q2, Q3 (1 of 1).
- Cause (read): `chain` (session/conversation/codex_file.rs:617-640) stops at a file it does not find without a problem, and `whole` (:831-833) takes all of the first one for taken back.

**Sessions that an older engine cleared** (store/mixed_up.rs). Three forms were checked; each mended main's fault in some folders and did harm in others, so it is taken out. On `9928bfad6` (`hidden/given.py`, `hidden/rule.py`): a transcript is given to a session it has nothing to do with, which then resumes in it; a resume goes on in another terminal's conversation; given words stand in the wrong place. Before: a typed `/branch` was sent back to its first file; two terminals cleared within 10 s lost their conversation.

### What held up
- Codex on `b00f8cf28`: 125 random walks with about 1,150 planned restarts, 220 interrupts and background commands, each chat against an import and that against the rollout: nothing lost, doubled or misplaced. 57 random trees of forks, going back and compaction, 18 of them with older Codex versions. Settling a whole chat nine ways, 18 of 18: notices, approvals, errors and cut answers stay. Eleven kinds of bad rollout: nothing older lost. An answer stays in one piece for a live reader, 18 of 18, better than main.
- The repo's fuzz with 100,000 new seeds: no message, answer or heard call missing at the end.
- Claude on `9928bfad6`: 80 of 80 walks without an older engine; errors in a row with kills, `/branch`, `/clear` and `/compact`; three rounds of the scripts, 109 of 117 without a FAIL and the other 8 known.
- Codex beside Claude in one folder, 10 of 10.
- Update restarts that leave agents running; going back to main and forward again.

### For later
- Codex before 0.160: a command that pauses keeps only the end of its output in the saved chat (`history/oldout.py`, 7 of 9); a refused command's result is empty.
- The engine killed within 0.3 s of asking for a fork: its Codex is in an empty thread (main too).
- A session stays at "responding" when Codex can't resume for a missing file, and a Claude terminal after an interrupt or a failed `/compact` (main too).
- A message sent right before a kill is lost (a later pull request).
- Results in a `/branch` stay after that branch was rewound (fuzz only, 2 of 100 seeds).

### Not tested
- Updates from older engines on `9928bfad6`, as that part changes again: `hidden/rule.txt` and the walks with older versions run on the next commit.
- macOS, Windows, release builds, real accounts and models, CI.

## Part 4: the last gate

Checked: `e661bb0fc`, the head of #229, and what led to it (`bfb0f6215`, `05f6bf04d`, `7117c04a8`). Bar: no chat history lost, and no words of one chat in another for good, where main does not do so.

**Verdict: merge.** Two rare cases touch the bar by its letter (K1, K2). They are no reason to wait.

Found and fixed on the way:
- L1: two terminals of one folder, one cleared under the older version, both open through the update: the other one's words stayed in a chat for good (`hidden/rule.py check live-open-clear`). 3 of 3 wrong on `05f6bf04d`, 3 of 3 right on `e661bb0fc`.
- L2: a message to a cleared terminal was not shown until the next start (`claude/close_open.py`). Wrong on `7117c04a8`, 8 of 8 right on `e661bb0fc`.
- S-A (`settle/middle_gone.py`), and copies of a rollout that made a chat lose text (`settle/copies_piece.py`): right.

Known and left:
- **K1.** `kill -9` within half a second after the first hook of a terminal whose row names another's file: that one's words stay in its chat. 2 of 2 when aimed at (`live-open-bkilled`, `live-open-bbothkilled`). Main drops them. No own word is lost.
- **K2.** Pi without a terminal that exits right behind a very fast, long answer: its end is lost. 12 of 12 chats on `bfb0f6215`, 3 of 8 on main; shorter answers 16 of 16 on both (`others/fast.py pi rpc n=4 words=25000 exits`, a stand-in).
- Several terminals in one folder, one cleared before and again after the update: what is said then stands in a session of its own. Main does the same.
- A message sent behind a `/clear` to a terminal that was cleared before the update never arrives. Main does the same, 5 of 5; `cb1d564` 0 of 2.
- Going back a version with two terminals open; words that stand in two sessions; single rollouts that somebody removes for good (`history/gone.py`); a packed rollout (`settle/packed_back.py`).

Runs on `e661bb0fc`: `close_open.py` 8, `cleared_close.py` 12, `upgrade.py` 3, 22 live flows, the update list once (21 comparable runs: no session shows less than main did just before), one or two of each older finding. On the commits before it, which differ only in the parts above: `recheck.sh` 162 of 162, walks of Codex (145) and Claude (about 100 with older versions), 97 trees of forks and going back, stored states of older versions, bad files, fuzz, every provider once, and many agents at full speed.

Not finished when this was written: `hidden/own_stays.txt` and the stored states on `e661bb0fc`, the last fuzz, and one Claude walk. Not tested: macOS and Windows beyond GitHub's own run, release builds, real accounts and models.

### Afterwards: `e014ec0d0`

The fixes for K1 and K2 came after that verdict. **Verdict for `e014ec0d0`: merge.**
- K2 is fixed: 28 of 28 chats whole (`others/fast.py pi rpc ... exits`, `others/pi_exit.py`), and a session still stops within 0.1 s.
- K1 is fixed where the other terminal has spoken since the update (`live-open-bbothkilled`, 3 of 3). Where it has been silent its words still stay (`live-open-bkilled`, 3 of 3): nothing says yet whose they are. To go by the terminal's own hooks alone could take words of its own, so this is left as a limit.
- The new rule takes words out of a chat at a start. In 24 flows from main with `/clear`, `/branch`, `/resume` back and forth, a late subagent and kills, one run each, every own word is in some listed session (`hidden/own_stays.txt`).
- The update list: 21 comparable runs, no session shows less than main did just before. Six new walks held.
- Not finished when this was written: the same flows from `d86be390` and on the new build alone, and the stored states.

### Other providers: last numbers (bfb0f6215 and e014ec0d0)

- Nothing lost, doubled or misplaced that 27cf9aa59 does not show too.
- Pi without a terminal that exits right behind its last line: whole in 28 of 28 chats on e014ec0d0. Before, most such chats lacked the end, on 27cf9aa59 too.
- 15 agents writing fast at once: `GET /sessions` takes 0.03 to 0.07 s (half of the requests) on bfb0f6215, 0.11 to 0.81 s on 27cf9aa59.
- The price, while somebody reads the live stream: more CPU in the engine (Codex 113 s against 54 s, Claude 86 against 58, Pi 49 against 36). The reader also gets 5 to 50 times as much of it as on the build before. Not measured without a reader.
- One of 3 runs of 15 OpenCode stand-ins hung on bfb0f6215; cause not seen. e014ec0d0: 0 of 3; 27cf9aa59: 3 of 5 had an agent stuck or without its whole answer.
- Codex with an answer of 250,000 pieces stops in the middle, on 27cf9aa59 too.
- Not tested: an approval answered in the middle of a fast stream, real Copilot and real Pi, release builds.

## Part 5: after the merge of #229

**The verdict "merge" above missed one fault (must-fix), in `e014ec0d0` and the merged `e48c929d7`.** `hidden/rule.py check first-other`: under 27cf9aa59 two terminals are open in a folder, and the first input of one is `/clear`, so its first transcript is never written. After the update it is resumed. Claude finds no conversation and ends at once, and the chat loses its own words; they are then in no session. 2 of 2; 27cf9aa59 keeps them. The file of Claude is still there. Cause: `SessionState::never_left` took the `SessionEnd` of that Claude for proof that the session had never been in the other transcript.

**#235, `af1508059`: merge.** `bcc028906` is the fix, `af1508059` keeps the row's transcript too.
- first-other: 17 of 17 on `bcc028906`, 15 of 15 on `af1508059`, with kills, restarts, several resumes and a fork.
- 123 own-word flows on `bcc028906`, one pass: 102 without a remark, 21 with the same known differences as `e014ec0d0`.
- Normal ends behind `/clear`, `/resume`, `/branch`: 40 of 40; open through the update 16 of 20, the 4 as on 27cf9aa59.
- Who already lost words gets them back only by opening the outside conversation.
- Known: a session in doubt, resumed by its own id, lacks words if `chats.db` is removed.
- Not tested: a row without a path whose first hook heard is its end, when something was said before.
- First transcript written and deleted since (`hidden/gone_since.py`), on `af1508059`: 24 runs, no own word lost that was still in a file at the update. In the 13 where the session was ended before or not in doubt the words stay in its chat. In 11 in doubt and open through the update they stand, after a resume, in a listed session of their own only, as on `e014ec0d0`; 27cf9aa59 shows them in both. The only hook that named the missing file was the `SessionEnd` of a resume that found nothing.
- Price: another's words in a session in doubt stay in it after a resume that found nothing, as on 27cf9aa59.

## Part 6: #248, Claude terminals that hang, and messages on their way

Checked: `13c00d970`, `fbce8c227`, `f40cc0477`, `bc6147970`, `d8bf43cec`, `1fa6e8e36`, `41c0a12f4`, `e32d2f84f`, `4b8f5af55`, `2257dab48`; real npm Claude Code 2.1.358, a local fake model, main `02647bd42` as control. Bar: a message lost or doubled, a draft deleted, a turn ended while Claude works, or worse than main.

**Verdict for `b1d32fe79` (`2257dab48` and one character in a test): merge.**

It mends: a terminal that stays at "responding" after a canceled or failed `/compact`, or an interrupt before the first word; messages waiting for a busy Claude terminal, which main loses at every engine restart (6 of 6); tags of Claude's own around long messages.

Found on the way and fixed: a wrong end while two subagents work; the next message glued to the prompt that Claude puts back; messages that stood twice after a kill (long ones, several taken as one prompt, 13 kinds of text that Claude changes, behind a draft); the second of two equal messages gone; a chat saved without its provider, hidden at the next start.

Numbers, each on the commit named: wrong ends 102 runs, drafts 58, kills at the records 109 (`41c0a12f4`); behind other text 54 tries (`4b8f5af55`); smoke 17, files and errors at a turn's end 23, saved chats 17 (`2257dab48`); the 94 stored states (`41c0a12f4` and `2257dab48`). None failed. Retention and backup on `2257dab48`: 15 of 16, the 16th as on main; one `kill -9` in the middle per case.

Known, main the same or worse: of several waiting messages the later ones are lost if Claude itself dies within some tenths of a second after it took the first (here 10 of 10 where Claude had split them, main 12 of 12); "ok" typed behind a person's "is that ok" when Claude then dies; a message that the user's own hook refuses; the row stuck when a subagent's end was missed.

The update to this version still loses, once, what waits in a busy terminal: the old engine has it only in memory.

Not tested: other Claude versions (the status file needs 2.1.172), Pi, macOS and Windows, release builds, real accounts.

Measured later: with nothing killed, Claude takes waiting messages as more than one prompt as often on main (23 of 140) as on `2257dab48` (19 of 140). So writing them down in one step would not help; the row of the first prompt must not count as proof for the second (`in_chat()` in `session/unsent.rs`). To check such a fix: `early/splitdies.py 2 10 slow` and `3 10 slow`.
The full list of wrong ends ran on `41c0a12f4`; on `2257dab48` only six of them.
