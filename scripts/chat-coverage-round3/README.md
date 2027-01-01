# PR #229, third review round: the fixes

Reviewed: `4ef3b2c11` ("new"), against `27cf9aa59` and `d86be390`, 2027-01-01, on Linux, debug builds.
Agents: Claude Code 2.1.358, Codex 0.180.0 and OpenCode 1.19.6 from npm, in throw-away homes with a made-up key against a local fake model.
The machine's own `claude` was off the PATH and `WKS_CLAUDE_BIN=/nonexistent/claude` was set; the npm copy was named in each test's `config.yaml`. `WORKSPACER_USAGE_POLL_ON_BOOT=0`.
No app code was changed.

**Verdict: five must-fixes.** Every must-fix and R1 to R5 were run twice or more; the runs were repeated by a second tester, for M3 with `/clear` only.
Paths are under `services/claudemon/src/`. "Cause" is read from the code unless it says otherwise.

## Must fix

### M1. Codex: an engine restart in a turn leaves a call behind the answer, or cuts the answer in two, for good
The rest of P2. The rollout is right, and so is an import into an empty chats.db. The saved chat stays wrong over restart, stop and resume. 27cf9aa59: right in (a); in (b) and (c) the answer lacks its start while the agent runs and is whole after the stop.

Calls that only the rollout has are not rare. Codex 0.180 tells its driver nothing of `get_goal`, `create_goal`, `list_agent_models`, `wait_agent`/`send_input` for an unknown agent, an unknown tool, bad arguments or a missing picture (`cody/file_only.py`). The kill tests used the picture and bad arguments.

| | Steps | Happened | Runs |
|---|---|---|---|
| a | Codex at work on a turn; `kill -9` the engine, start it; the next thing Codex does is such a call (`view_image` of a missing file); then it answers. `cody/graceful.py stream\|pty kill` | Answer, then the call. `get_conversation lastMessage` is null ("may not have replied yet"), `workspacer logs --last` says "has not replied to its last message" | 7 of 7 |
| b | A call; restart; such a call and a slow answer; restart in the answer. `cody/two_kills.py stream\|pty image\|bad` | First part of the answer, the call, the rest. `lastMessage` has only the rest | 6 of 6 |
| c | A turn of such a call, 110 ordinary calls and a slow answer; one restart in the answer. `cody/long_turn.py stream\|pty 110` | As b | 4 of 4 |

Should be: the calls where the rollout has them, one whole answer behind them, and that as the last reply.

Cause of a and b: a turn joined while it runs is caught up again at its end (`missed`, providers/codex/prompt.rs:616). That reading starts within the turn with `Joining::after = None` (session/conversation/file.rs:602), so a first new item has nothing to stand behind and `in_place` puts it at the end.
Cause of c: `Held::order` and `in_place` look at the last 200 items only (`LAST_WORDS`), and what has no place there goes to the end.

### M2. Codex with a model that counts its call ids: calls are lost or doubled after a restart in a turn
For local models that begin with `call_0` every turn; real OpenAI ids are unique. 27cf9aa59: right.

- **Lost:** two turns with calls; restart at rest; in the third turn kill before its calls and start after two of them. Those two are missing for good; with `same` the third call also stands behind the answer. `cody/same_gap.py stream|pty same|turn`. With a single kill (`norest`) the call made after the start stands behind the answer. 8 of 8 in all.
- **Doubled:** in a session's first turn: a call; kill and start; two more calls; answer. The two are there twice: `m-1 m-2 m-3 end-1 m-2 m-3`. `cody/first_turn.py stream|pty turn`, 3 of 3.

Should be: every call once, in its place.
Cause: `held.known` counts an id over the whole chat while only this turn is read again (file.rs:833), so calls of earlier turns stand for the missing ones. `told_by_rollout` (providers/codex/tui.rs) asks for the id in any turn. Before a first turn has ended there is no tip, and a counted call the chat has counts as new.

### M3. Claude terminal: `/clear` or `/resume` as the first thing leaves the chat empty
- **Steps:** start Claude in a terminal without a message; send `/clear`, or `/resume <id>` of a conversation begun by hand; have turns. `clara/first_clear.py pty`, `clara/typed_resume.py first`.
- **Happened:** Claude answers and its file has all, but the chat is 200 with no items: while it runs, after kill and start, after a stop, after a resume. `/clear` 7 of 7, `/resume` 3 of 3. In the app (stream) it is fine.
- It comes back only if the engine starts with the session stopped and nobody opens the chat for about 10 s (the background import).
- **Should be:** the turns are shown and saved as they happen.
- **27cf9aa59:** shows the chat (it cannot resume that session, though).
- **Cause:** Claude never wrote the first file, but `goes_on_in` records it in `earlier_transcripts`. The tail begins with it (session/conversation/tail.rs:472-556) and fails at every poll. `daemon/chat_import.rs` skips files that are not there; the tail does not.

### M4. Claude: after going back a version and forward again, a session with a `/clear` loses words
Neither half is the known limit (words after a `/clear` that was made on the old version). Seen with both 27cf9aa59 and d86be390 as the old version.

- **In the app** (`ida/ida_back.py c27|d86 stream`): new: say w-1, `/clear`, say w-2, end. Old: resume, say w-old, end. New: resume. The chat is `w-1 w-2`, and stays without w-old after resume, stop, restart and import. The resumed agent does not know w-old. 6 of 6 (with `ida_versions.py`). Should be: the chat has it ("what was said under it is added when this one next reads the chat", chat-store.md), and the agent goes on from it.
  Cause: the old version writes into the first file, which is an earlier one now, and `behind_from` never looks at the growth of an earlier file.
- **In a terminal** (`ida/ida_back.py c27|d86 pty`): the same, then on new: say w-3, `/clear`, say w-4. From that `/clear` on nothing is shown until the session has ended and is imported. Going back once more before that loses it for good. 5 of 5.
  Cause: the old version sets `transcript_path` to the first file, which `earlier_transcripts` has already. `goes_on_in` (session/state/mod.rs:863) then pushes it a second time: `[A, A]`, C. The tail finds its place with `position()`, always the first A, and never gets to C.
- **27cf9aa59:** the code is new here. There the resumed agent is in the first conversation after any `/clear`.

### M5. Claude terminal: subagent chats from before a `/clear` are never saved
- **Steps:** a subagent, `/clear`, a subagent, `/clear`, a turn; open the subagents; end the session; restart; `import-chats`. `ida/ida_kids.py pty`.
- **Happened:** both are 404 "nothing of that subagent's conversation was kept" at each of these points. chats.db has no row for them although their files are there, so they are gone once Claude deletes those. 5 of 5. With one `/clear` it is the one from before it.
- In the app they are 404 while the session runs and are saved when it ends (3 of 3).
- **Should be:** saved and opened like the others.
- **27cf9aa59:** in the app the first opens and the second is 404. No comparison in a terminal: there `/clear` ends the session (409 to the next message).
- **Cause:** `children_of` (providers/adapter.rs:263), which `bring_up_child` and `bring_up_children` use, looks beside the current transcript only. An import of a chat that is up to date skips the earlier ones.

## Should be fixed

- **R1. A healthy chat that was left out after two engine deaths, then resumed: its old words come behind the new ones for good** (Claude in the app 5 of 5, Codex 1 of 1). Until the import is asked for they are not shown, and nothing says so; the agent does remember them. `ida/ida_leftout.py claude|codex stream [grown]`. Cause: daemon/spawn.rs:1202 only logs a failed `bring_up_whole`, so by the code any import that fails at a resume does the same. 27cf9aa59: lacks the old words while it runs, in order after the stop. Close to a must-fix; it is here as it takes two deaths within one import.
- **R2. `/resume` in a terminal back to a conversation with an API error adds the error again at the end, each time, for good** (3 of 3). `clara/typed_resume.py back`. The same harm as P3 by another way. Words and memory are right. Cause: reactions.rs:198 takes the error's `message_id` off, the one read from the file has it. 27cf9aa59: no doubled error, but it loses the other conversation's words.
- **R3. A terminal already cleared under 27cf9aa59, running through the update and cleared again on new, goes on in a second session of the list.** The user's own one never shows it, and its resume goes on before the first `/clear` (3 of 3). `clara/upgrade.py pty`. Near the known limit, but this `/clear` is made on the new version.
- **R4. A Codex fork loses its beginning when the packed file it builds on can't be unpacked at its import** (cut, over 2 GB, or a full disk). The fork counts as saved, and a repaired file does not bring it back (3 of 3). `ida/ida_base.py`. Needs `local_thread_store_compression`, off by default. Cause: codex_file.rs:481 only logs. 27cf9aa59 reads the file each time (read, not run).
- **R5. Claude in the app: `/clear` waits behind a running turn, the engine dies, and the agent dies too before the engine is back:** the answer after the `/clear` is missing for good and a resume goes on before it (11 of 15; 27cf9aa59 6 of 6). `clara/killclear.py stream 6 50 'queued behind a turn' dead`. With the agent alive it always held.
- **R6. A message sent behind a `/clear` to a terminal that is working is dropped without a word** (8 of 9; 27cf9aa59 4 of 4). `clara/after_clear.py pty busy`. Cause: the SessionEnd of `/clear` clears the waiting messages (session/store/hooks.rs:247).
- **R7. The two-deaths count begins anew once a left-out session was used:** the same file then ended the engine twice more (3 of 3). `ida/ida_crasher.py`. Cause: store/chats.rs:772, `far` has the chat's own length in it.
- **R8. A subagent's file that ended the engine twice is told nowhere but when it is opened** (2 of 2). `ida/ida_count.py`.
- **R9. `/branch` typed in a terminal counts the copied conversation's cost twice** (2 of 2; 27cf9aa59 right). `clara/branch.py`. Cause: `fold_session` in session/usage.rs adds the files up.
- **R10. A session of the app, or a fork, resumed as a terminal takes no messages** (2 of 2; 27cf9aa59 too). `clara/switch.py`.
- **R11. One Claude conversation open in two terminals:** words of the other one are missing while it runs and come at the end after a stop. In made-up transcripts read in pieces some were lost for good (39 of 600). `ida/ida_open_twice.py`, `ida/ida_trees.py`. Not run on 27cf9aa59.

## Minor
- A reader with a `sinceSeq` gets items that were put in their place a second time (`cody/react.py`, 1 run).
- A healthy 60,000-item file is left out after two `kill -9` at the same spot. That is told, and asking again brings all.
- Deleting a left-out session leaves its id and count in `reading`; no words.
- In a terminal, the middle conversations of a cleared session are listed as outside ones too.
- The cost shown drops at a `/clear` in a terminal ($0.0057 to $0.0033), as Claude's own total starts again. 27cf9aa59 drops to 0.
- An outside conversation that was continued with `/clear` first: if chats.db is lost, the import lacks its first words.

## What held up
- **Claude:** many `/clear`s with stop, resume and restart; five Claudes in one folder clearing at the same moment, one of them by hand; forks before, at and after a `/clear`, in forks and of forks; ask_fork; account moves in the app; rewinds and `/compact` mixed in. 53 kills around a `/clear`: only R5 failed. About 90 more in random walks: two walks each lost a message sent just before a kill, which was taken for the known limit. Costs in the app exact.
- **Codex:** well over 20 random kills, with every failure but those under M1 and M2 a documented limit. Forks that go back to before the fork: 8 random trees of up to 7 sessions, originals untouched. Chats on 25,800 items: original, fork, fork of a fork and one gone back, exact item by item, also after 20 killed imports; 2.5 to 4.2 s.
- **Many at once:** 10 Codex, 6 Codex + 4 OpenCode, up to 25 sessions, also while others reattach: each had its own port and only its own words. Several OpenCode servers that start together in a new home can crash on their own database, also without Workspacer.
- **Import:** 22 kinds of damaged files, among them a 3 GB bomb, full disk, a 60 MB line: told, the others go on, nothing left behind, a repaired one comes in. Two real out-of-memory crashes: left out, told, and read when asked.
- **Rewinds:** 50,000 in 5.2 s and 250 MB. 1,150 random transcripts of one writer equal a separate model in Python.
- **Delete:** several transcripts since `/clear`, only subagent chats, during an import, 48 cut by `kill -9`: all there or all gone, nothing comes back, others untouched.
- **Going back and forward:** Codex all right, and Claude all right without a `/clear`; deleted stays deleted in every case.

## Not tested
- macOS, Windows, release builds, real accounts and models.
- Undo in the app mixed with `/clear`; a by-hand `/resume` at the moment a Workspacer Claude clears; rows put back after eviction; hooks that come late.
- Costs, account moves and Codex in a terminal over a version change.
- Rollouts copied by older Codex versions; two calls with one id in a single answer; a named pipe in place of a rollout.
- M1 through a parent that waits for the reply, or a hand-off: only `lastMessage` and `logs --last` were looked at.
- CI and the repo's own tests were not run here.

## Running the scripts
`build.sh` builds the three versions. The scripts expect worktrees and builds under `/home/user/rev`, and `scripts/chat-coverage` of `claude/sweet-goodall-3t9ttc` with `rig.patch` at `/home/user/rev/cov`.
`COV_BIN=/home/user/rev/bin/c27` runs one on the old build. Each script's first lines say what it takes.
Some checks marked FAIL are the script's own: `clara/twoclaudes.py` from its `claude -p` step on, and the "without the saved chat" line of `ida/ida_back.py`.
