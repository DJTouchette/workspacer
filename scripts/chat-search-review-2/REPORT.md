# Chat search, review round 2 of 3

Reviewed: `46100a6b3`, 2027-01-01, on Linux. Compared with round 1's `fc653ee30`, PR 3 `4ef3b2c11` and main `0efb48d3d`.
Review only. No app code was changed.

**Verdict: not ready yet. Two must-fix findings. In both, search leaves out something that was said and does not say so.**
Round 1's must-fix items are fixed, except for one rest in subagents' chats (S4). Deleting and going back to an older version hold:
no chat was lost, and search never showed a deleted chat, except in one rare race (S5). The slow searches have a known cause,
and it is not new.

How tested: release engines, debug hubs and apps. Codex, Copilot, OpenCode and Pi were the real programs with a local fake model.
Claude and Antigravity were stand-ins. No account was used. The real `claude` was never started.
Every area has a `FINDINGS.md` beside its scripts, with more detail than this page: [words](words/FINDINGS.md),
[apps](apps/FINDINGS.md), [deletes](deletes/FINDINGS.md), [rollback](rollback/FINDINGS.md), [providers](providers/FINDINGS.md).

"Run" = tried on that version. "Read" = seen in the code. "Traced" = followed while it happened. File paths of the engine are below `services/claudemon/src/`.

## Must fix

### M1. A typed message is not found when it begins like one of Workspacer's own texts
- **Steps:** send `[Request interrupted by user]`, a new line, and `this line is in the log I pasted, zqcl05x please explain`. Search `zqcl05x`.
  The same with `<system-reminder>…</system-reminder>` and a question below it, `[fleet] is the prefix of our trucks service, …`,
  `<bash-button> is my web component, …`, `# AGENTS.md instructions for the new repo: write them, …`.
- **Happened:** nothing is found, and `incomplete` is not set. The chat shows the message, and Find inside the chat counts it.
- **Should:** it is found as the user's words.
- **Runs:** 15 of 15 such messages missed, in each of 6 runs (Claude stand-in, Codex, Copilot, ACP): live, after a kill, and indexed.
  I repeated it once with Codex: 15 of 15 missed.
- **Cause (traced):** `said()` (`session/conversation/search.rs:57`) drops what `is_user_request` (`crates/workspacer-kernel/src/user_request.rs:40`)
  refuses, and that looks only at how a message starts. `is_injected_meta` (`session/conversation/rows.rs:30`) already has a better rule for tags.
- **Before:** new. `fc653ee30` and main find all 15 (run).
- It does not happen often. It is a must-fix because this round's fix caused it, the miss is silent and permanent, and a repair after the
  release means a new `FORMAT` and indexing every chat again. Do S1 together with it.
- Script: `words/typed.py`

### M2. After `/clear`, what a Claude subagent said before it is not found
- **Steps:** start Claude. Let a subagent say something. Type `/clear` and send one more message. Nobody searched before the `/clear`.
  Search for the subagent's words.
- **Happened:** nothing is found, and `incomplete` is not set. Opening the subagent's chat gives 404.
  A headless session: until the session ends. A terminal: until the next import of all chats (hourly), even after the session ended.
- **Should:** it is found, as the parent's own words from before the `/clear` are.
- **Runs:** headless 11 of 11 sessions. Terminal: a subagent still at work 5 of 5, a finished one 4 of 5. I repeated it once, headless: the same.
- **Cause (read, and it fits what is in `chats.db`):** `bring_up_children` (`daemon/chat_import.rs:585`) asks `children_of`
  (`providers/adapter.rs:263`), which looks beside the present transcript only, not beside `earlier_transcripts`.
- **Before:** `fc653ee30` (run): the same in a terminal. Headless it was the other way round: words after the `/clear` were missing. main has no such search.
- **Doubt:** tested with a stand-in. It is so if a real `/clear` leaves the subagents' files with the old conversation, as the engine's own docs say.
- Script: `providers/prov_clearkid.py`

## Should fix

### S1. Three texts that Workspacer writes are still found as the user's words
- **Steps and runs:** switch a chat to another provider (2 of 2), have the agent write the handoff brief (2 of 2), continue a session on another
  machine (4 of 4). Search `handoff`, `"another AI coding agent"` or `"uncommitted change"`.
- **Happened:** found with `kind: user`. The third is the worst: the whole brief follows, so the agent's answers and lines such as
  `- [tool] shell: …` count as the user's words.
- **Should:** not found, or not as the user's.
- **Cause (read):** missing in `NOT_THE_USER`: `TAKEOVER_LEAD` (`crates/workspacer-kernel/src/session.rs:134`), "Stop what you're doing and write a handoff
  brief" (`services/hub-rs/src/services/sessions/live_controls/handoff.rs:8`), "You continue the work of an agent on another computer"
  (`services/hub-rs/src/services/topology/session_move/parts.rs:1231`).
- **Before:** `fc653ee30` and main too (read). Scripts: `words/hubtext.py`, `words/moved.py`

### S2. A Claude chat that had a `/clear` on main lacks a part, and nothing says so
- **Steps:** run main. One message, `/clear`, one message. Stop. Start `46100a6b3`. Having run `46100a6b3` before makes no difference, so a first update from main has it too.
- **Happened:** a part of the chat is missing in the chat and in search, `incomplete` is not set. The words are still in Claude's own file.
  - Resumed in a terminal, Claude goes on from before the `/clear`, and the missing messages come behind later ones (2 of 5 chats).
  - A terminal that runs on from main to this version is in History twice, and its messages are found twice (8 of 8 runs; 0 of 1 where `46100a6b3` had not cleared the chat too).
- **Should:** in the chat, in order. Or the chat and search say that a part is missing.
- **Runs:** 10 of 10 chats after a clean stop. After `kill -9`: terminal 5 of 5, headless 0 of 5.
- **Cause (rows traced, code read):** main does not record `earlier_transcripts`. `behind_from` (`session/conversation/tail.rs:530`) skips earlier files that
  grew. `files_of` (`daemon/chat_import.rs:170`) and `claude_transcripts` (`daemon/spawn.rs:944`) do not look at `<session id>.jsonl` when the row names another file.
- **Before:** main shows no more itself after a restart of its own, so nothing gets worse. PR 3 and `fc653ee30` do not have it (run).
  The docs name the limit, but not the silence, the wrong order or the second session.
- This is the one case where "everything new is found" fails after going back. Script: `rollback/clear.py`, `rollback/ghost.py`

### S3. Terminal app: with a busy agent, the opened message leaves the screen
- **Steps:** a chat of more than 400 items whose agent works fast. `<leader>/`, an old message, Enter.
- **Happened:** the message is there, and within a second the view is 2 to 4 messages further on. No notice.
- **Should:** it stays.
- **Runs:** real Codex with instant tools 3 of 6 wrong. Codex with one tool a second 0 of 6. Claude stand-in, which writes in bursts, 9 of 13. Agent at rest 0 of 60.
- **Cause (read):** the hub's `ready` asks for a second read (`apps/tui/src/app/session.rs:61`). Its window starts later, and the scroll is corrected only
  for a wider read (`apps/tui/src/app/mod.rs:778`).
- **Before:** `fc653ee30` too (run, 6 of 7). Script: `apps/tui_running.py`

### S4. Terminal and desktop app: in a subagent's chat, a match opens at the last message with the same words
- **Steps:** a subagent's chat says "please rerun the otter suite" 50, 450 and 451 messages from the end. Search `rerun otter`, open the second or third.
- **Happened:** the one 50 from the end opens. **Should:** the one chosen. `/m-next` is right (3 of 3).
- **Runs:** 4 of 4 wrong in each app. This is the rest of round 1's M2.
- **Cause (read):** terminal: the answer for a subagent's chat has no `item_ids` (`daemon/api/conversation.rs:858`). Desktop: `is_hit`
  (`apps/native/src/conversation/find.rs:56`) takes the same time *or* the same words, and the last that fits wins.
- **Before:** `fc653ee30` too (run, 2 of 2 in each). Script: `apps/sub_long.py`

### S5. A chat deleted in the moment it is resumed can come back
- **Steps:** resume a stopped Codex session and delete it 0 to 50 ms later.
- **Happened:** the delete says 200 and the resume is refused, yet the chat is found. After a restart it is in History again.
- **Should:** gone.
- **Runs:** 4 of the 15 times in which the delete won and the resume was refused (60 tries). Claude headless 0 of 2.
- **Cause (read):** the spawn (`daemon/spawn.rs:1200`) lifts the delete and reads the provider's file before the start can refuse. On a refusal only a fork is undone.
- **Before:** `fc653ee30` too (run, 5 of 11). Needs two clicks or two devices at almost the same moment. Script: `providers/prov_delrace.py`

### S6. Text of chats that an older version deleted stays in `state.db`
- **Steps:** an older version deletes chats while it imports. Update. Start twice. Look for the first prompts in the bytes of the files.
- **Happened:** the first prompts are still in unused parts of `state.db`. No search or page shows them.
- **Should:** gone.
- **Runs:** main left text in 2 of 3 runs, PR 3 in 3 of 4 and in 3 of 7, `fc653ee30` in 2 of 4. After two starts of `46100a6b3` most of it was still there
  (1 of 2, 2 of 3, 2 of 3, 2 of 2).
- **Cause (read):** nothing writes the file anew; `store/compact.rs:285` does so only when most of it is free. One `VACUUM` of this small file
  at the first start after an older version would end it. What `46100a6b3` deletes itself leaves nothing.
- Scripts: `deletes/leftovers.py`, `rollback/gaps.py`

### S7. Quitting while a big file is written anew loses messages just sent
- **Steps:** damage the index of a 1.47 GB `chats.db`. Talk to five agents. Stop the engine (SIGTERM) in the 8 to 12 s of the rewrite.
- **Happened:** 2 to 4 messages that were answered with 200 are in no chat afterwards. **Should:** saved.
- **Runs:** 4 of 4. With 516 MB 0 of 3. Without damage 0 of 3.
- **Cause (partly traced):** the `VACUUM` holds the writer (`store/chats/index.rs:886`), and the stop waits 5 s (`daemon/mod.rs:479`).
  Interrupting it at a stop would do: `search_rebuild` makes the next start do it again.
- **Before:** new. `fc653ee30` does not rewrite the file. Rare. Script: `deletes/live.py`

### S8. Looking at 300 chats is slow because of Codex's folders
See "Speed". It is not new, and nothing but the search itself waits for it.

### S9. What a subagent said in a turn that was taken back is still found
- **Steps:** a turn with a subagent, then revert (Codex) or rewind (Claude terminal). Search the subagent's words.
- **Happened:** found, also after a kill, an import and without `chats.db`. **Should:** not found, like the rest of that turn.
- **Runs:** Codex 2 of 2, Claude stand-in 2 of 2. **Cause (read):** nothing ties a subagent's chat to the turn that began it.
- **Before:** `fc653ee30` too (run, Codex). Script: `providers/prov_backkid.py`

### S10. Agents can still see the first prompt of a deleted Claude chat
- **Steps:** delete a Claude chat from History. An agent calls the tool `list_resumable_sessions` for its folder.
- **Happened:** the chat is listed with its first prompt. **Should:** left out. No app shows it.
- **Runs:** 3 of 3. **Cause (read):** `sessions.forDirectory` reads Claude's own files, which a delete leaves on purpose, and does not check for deleted sessions.
- **Before:** `fc653ee30` and main too (run). Script: `deletes/fordirectory.py`

### S11. Search inside one chat is still slower than before chat search
- **Steps:** `GET /sessions/:id/find?q=…` on chats of several lengths, 15 searches each, p50:

| Items | PR 3 (no chat search) | `fc653ee30` | `46100a6b3` |
|---|---|---|---|
| 409 | 11 ms | 17 ms | 14 ms |
| 1,654 | 21 ms | 46 ms | 35 ms |
| 20,000 | 199 ms | 562 ms | 367 ms |
| 60,000 | 572 ms | 1,710 ms | 1,094 ms |

- **Should:** about as fast as before; the message of commit `7817a0b` says so. Only very long chats are noticeable.
- **Cause (read, not traced):** every item, tool output included, goes through `fold` (`daemon/api/search/in_session.rs:69`). Its new short way for plain text
  (`crates/workspacer-kernel/src/search_text.rs:49`) still goes character by character. Script: `speed/find.py`

## Minor

| What | Runs | Before |
|---|---|---|
| 40 searches at once, with 20 running sessions of 40 subagents each: all searches of the next 9 s say `importing` with nothing to import. Every search starts its own look and they queue (`daemon/chat_import.rs`, `is_ready_to_search`) | 2 of 2 | new |
| A Claude chat run here headless and continued in a second terminal: the new words are missing silently until ours ends. Ours as a terminal: found after about 0.3 s | 5 of 5 | yes |
| A conversation left by `/clear` and continued outside Workspacer is not found | 1 per mode | not run |
| A task one agent gives another (`spawn_agent`) is found as the user's words | 4 of 4 | yes (read) |
| The question an agent asked counts as the user's words | 2 of 2 | yes |
| `/m-next`: a deleted chat that the page still lists looks empty and is offered for resuming. Sending is refused with the right reason | 8 of 8 | yes |
| Desktop: for `a` or `a a` the reason "too short" shows only if the palette is otherwise empty | 2 of 2 | not run |
| Desktop: a stopped Copilot chat cannot be resumed; sending first shows a raw `410 Gone` or `409 Conflict` | each time | yes (read) |
| An older linked machine gives at most `limit` matches, and the last page says `truncated: false`. It is named as partly searched | 1 of 1 | yes |
| Rows of the index deleted by hand, but not all: silent misses for good. Damaged pages never did this | 5 of 5 | yes |
| Rewrite fails on a full disk, then a chat is deleted: three-character pieces of it (no text) stay until a start with room, and the reply does not say so | 2 of 2 | new |
| The rewrite needs about twice the file's size free. The doc says once | 1 of 1 | new |
| During the rewrite, a delete or resume waits for it (up to 16 s under load). Everything else stays under 1 s | 3 files | new |
| Another program reads `state.db` during a delete: the prompt stays in the file until a later delete, 1,000 more pages or a stop | 1 of 1 | yes |
| A damaged page map or free list is not mended, though a rewrite would. The app says that the file is damaged | 4 runs | yes |
| A subagent's file that is a FIFO makes every search say `importing` until a restart. Nobody has one by accident | 3 of 3 | yes |

## Round 1's findings

| Finding | Now | Runs |
|---|---|---|
| Terminal: a second match opens at the end | fixed | 56 of 56 openings right, up to 20,000 messages; round 1's scripts 7 of 7 |
| Terminal: opens at a later message with the same words | fixed in a session's chat; not in a subagent's (S4) | 18 of 18, linked machine 3 of 3 |
| Desktop: the view jumps away | fixed within its reach of 10,000 messages; beyond, it says so | 56 of 56; `fc653ee30` still jumps |
| Workspacer's own text found as the user's | partly: `[fleet]` texts, interruptions, summaries and Codex's context are gone; three texts are left (S1); and the fix goes too far (M1) | see there |
| Up to 5 s silent | running sessions: fixed. Stopped chats continued outside: as before, now in the docs | subagents 45 of 45 at once; stopped 20 of 20 found within 5.2 s |
| Hyphens, zero-width characters, variation selectors | fixed | every query |
| One character | fixed: `猫`, `🎉` are found, `#1` and `a a` give the reason | every query |
| A machine unlinked between two pages | fixed | 2 of 2 |
| Attached tickets lost over linked pages | fixed | 2 of 2 |
| `workspacer search -n 2` does not say there is more | fixed | 9 of 9 |
| Older linked machine: at most `limit` matches | not fixed, named as partly searched | 1 of 1 |
| `/m-next` reaches 1,500 turns | as before; docs and page say so | 7 of 7 |
| A deleted chat from an old list | terminal and desktop fixed; `/m-next` only if it no longer lists the chat | 9 of 9, 7 of 7, 2 of 10 |
| Claude continued in a second terminal | fixed if ours is a terminal, not if ours is headless | 5 of 5 |
| A question of the agent counts as the user's words | not fixed | 2 of 2 |
| Text of a deleted chat stays in the files | fixed for what this version deletes; leftovers stay (S6) | 0 of 62 runs left any |
| Search inside one chat three times as slow | partly: about twice as slow as before search in long chats (S11) | 15 searches for each of 4 chats |
| `chats.db` locked at the first start | fixed | 1 of 1 |
| Damaged index, then a delete: marks stay | fixed | 16 of 16 |
| `search_index` emptied by hand | fixed if all rows are gone | 2 of 2 |
| Searches take turns | as before: 8 at once 160 ms p50, one alone 27 ms | 64 searches |

About deleted text: 22 runs had an import, 6 agents answering and 24 deletes at once (528 chats, 8 of the runs with `kill -9`), and round 1's `importing` and
`streamed` ran 20 times each. After the delete, 1 s and 5 s later, after a stop, after a kill and after the next start, the raw bytes of `chats.db`, its `-wal` and
`-shm`, `state.db` and its `-wal`, and the temp folder had no mark of a deleted chat. All unused bytes of both files were 0. SQLite is 3.55.0 in engine and hub.
`fc653ee30` left text in 1 of 6 runs of the same script.

## Speed

2,000 sessions (1,278 Claude, 722 Codex), 1.1 GB `chats.db`, release engine, no other load unless it says so. The Codex files are in 300 folders, about one per day for most of a year.

| Search | `fc653ee30` | `46100a6b3` |
|---|---|---|
| that looks at 300 chats first (the first one after 5 s), p50 / p95 | 240 / 273 ms | **237 / 297 ms** |
| right after it, p50 / p95 | 23 / 28 ms | 22 / 27 ms |
| CPU time of one look | 199 ms | 210 ms |

**So the change did not make it slower.** The two versions do the same. In the builder's numbers, 22 ms is most likely a search without the look and 120 ms one with it. I did not have the builder's data.

**The cause: for every Codex chat, all of Codex's day folders are checked again.**
- `rollout_of` → `files_with_name` → `Folder::with_name` (`providers/codex_rollout.rs:476`, `:577`, `:539`) asks the disk for the time of every folder, for each chat.
- One look made 36,421 such checks: 121 Codex chats × 301 folders. That was 76% of its system calls, the same on `fc653ee30`. In the profile it is a third of the CPU time.
- With all Codex files in one folder, and nothing else changed, the look takes 145 ms instead of 237. With 900 folders it takes about 400 ms (some other load).
- The rest goes to one small database read per chat (a fifth, `is_up_to`, `session/conversation/import.rs:271`) and to some six hops between threads per chat, one chat after the other.
- Reading the folders once per look would save about 90 ms here, and more with each year of Codex use.
- It matters beyond the wait: a look that takes over 500 ms makes the answer say `importing` although nothing is to be imported.

**With running sessions**

| | Looks p50 | After a look p50 | `importing` |
|---|---|---|---|
| 25 at rest | 206 ms | 29 ms | 0 of 40 |
| 25 answering all the time | 610 ms | 84 ms | 11 of 40 |
| the same on `fc653ee30` | 618 ms | 60 ms | 7 of 40 |

Looking at the running sessions costs about 7 ms per search at rest. While they answer, 25 stand-ins and the engine share 4 cores, so much of that is the busy machine.

**Answers and saving are not slowed.** 24 agents answered all the time, in turn without and with searches, 18 s each:

| | Without | With a search every 0.5 s | Without | With a search every 0.1 s |
|---|---|---|---|---|
| a turn, p50 | 1,373 and 1,496 ms | 1,376 and 1,494 ms | 1,382 and 1,339 ms | 1,339 and 1,364 ms |
| sent until in `chats.db`, p50 | 307 and 304 ms | 182 and 273 ms | 280 and 152 ms | 161 and 203 ms |
| opening a chat, p50 | 13 and 28 ms | 12 and 33 ms | 14 and 14 ms | 10 and 20 ms |

The last two columns had the Codex files in one folder. Scripts: `speed/look.py`, `trace.py`, `profile.py`, `slowed.py`, `flat.py`; results in `speed/*.txt`.

## What held up

- **Going back and forward:** 123 random rounds over PR 3 and main and 8 over `fc653ee30`, with all seven providers, rewinds, deletes and `kill -9`. The old version always
  started. Every chat was whole, in order and not doubled. All words were found within 3 s of the start (once 8.7 s), deleted ones never. Most rounds on main had no `/clear` (S2).
- **Killed in the middle, then the old version:** while indexing, importing, making a damaged index anew, or deleting. Nothing was lost; 128 of 128 deletes were whole or not done.
  The older SQLite reads the newer one's files and its log.
- **The real `workspacer serve` of both older versions:** jobs, links, config, sidebar, History and the hub's SQLite file are right there and back again. 4 runs.
- **The rewrite of a damaged file:** `kill -9` in it 45 of 45 and while the new index is made 24 of 24: all chats the same, all found, deleted ones not.
  Full disk: usable, one try per start, no loop. About 1,300 messages sent during rewrites: none lost (but see S7). Damaged chats and index at once: nothing got worse, 6 of 6.
- **Providers:** all seven, headless and in a terminal where there is one: running, killed in an answer, restarted, stopped, resumed, archived. Right session, provider, title and message, no doubles.
  20 to 24 running sessions with searches, imports, resumes and deletes at once: 1,367 turns, nothing lost, doubled or out of order.
- **Deletes:** 27 chats over the providers, some while imports and searches ran: none came back, also after the provider's own file grew.
- **Words:** about 2,000 random messages against an independent rule, before and after indexing and after changes: no wrong match. 754 searches while answers streamed: none missed.
- **The new index format:** an index by `fc653ee30` is made anew. 73 searches meanwhile, every miss was announced. The result is the same as a fresh index (3 of 3).
- **Resuming from a match** in the desktop app uses the right provider and the same session (8 of 8). `fc653ee30` resumed Codex and Antigravity as Claude.
- **Who may search,** linked machines and paging: as in round 1, also while agents write and 600 chats are imported.

## Not tested

- The real `claude` and the real Antigravity. This matters for M2 and S2, which rest on how the stand-in does `/clear`.
- macOS, Windows, power loss, slow or network disks.
- The speed of a first import and index after an update.
- The terminal and desktop apps of PR 3 and main (not built). Those of `fc653ee30` were run on the older hubs, 20 of 20 checks.
- OpenCode in the apps. `猫` typed into the desktop app. An older linked machine in the apps.
- Real pull request, ticket and job messages (only the pull request and ticket headings, through the shared list), and what plugins send.
- Once, at load 39, a search gave no answer in 60 s. It did not happen again in later runs. Probably the load; not proven.
- The machine was very busy in the first hour and a half (load up to 35). Failures were run again before they were counted. The speed figures are from later, when it was quiet.

## Running the scripts

They were written for one machine and name its folders. `kit/env.sh` takes a real `claude` and all credentials out of the environment: source it first.
They need `scripts/chat-coverage` from `claude/ecstatic-heisenberg-q59mcz` with `kit/rig.patch`, round 1's scripts beside it, and the Claude stand-in: `services/claudemon/tests/support/agents.py`
with `kit/standin-claude.patch`, and for subagents `kit/standin-claude-subagents.patch` on top. `speed/` needs `bench.py` and `gen.py` from round 1 (`tools/search-review` on `claude/zen-mccarthy-umxgsl`).
