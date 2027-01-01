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
