# Chat search, review round 3 of 3

Reviewed: `419839098`, then `5be604353` and `d73d45fe6`, which fix what this round found. 2027-01-01, Linux. Compared with round 2's `46100a6b3`,
PR 3 `4ef3b2c11` and main `0efb48d3d`. Review only. No app code was changed.

**Verdict: ready, as far as this review reaches. No must-fix is open at `d73d45fe6`.** The round found one must-fix. It is fixed, and I checked that.
Round 2's two must-fix items are fixed. Nothing that puts a user's chats at risk was found. A few small silent misses are left, listed under A.

Two things to know before a release:
- A Claude chat that had a `/clear` on main still lacks a part, silently. That is being fixed on #229's side (A2).
- The real `claude` was never run. Everything about Claude rests on a stand-in.

How tested: as in round 2, with the same rules. Real hub, engine and apps; Codex, Copilot, OpenCode and Pi are the real programs with a fake model; Claude and Antigravity are stand-ins.
Every area has a `FINDINGS.md` with more detail: [words](words/FINDINGS.md) and its [last look](words/r4/FINDINGS.md), [apps](apps/FINDINGS.md), [deletes](deletes/FINDINGS.md),
[rollback](rollback/FINDINGS.md), [providers](providers/FINDINGS.md). They name the build of each row. Most runs were on `419839098`; the three commits after it were checked where they changed something.

## Found and fixed in this round

| Finding | Runs on `419839098` | After the fix |
|---|---|---|
| **W1, must-fix.** A Claude message that is only XML named `<command-…>` or `<local-command-…>` was gone from the chat and from search | terminal 2 of 2, from the transcript 8 of 8 | `5be604353`: 3 of 3 runs, all 7 providers |
| W2. A message of Workspacer's own with one of its closing lines in the middle (`>>>` in a review comment, a quoted fleet line) was found as the user's | 172 of 172 kinds of update; real parent and child 2 of 2 | `5be604353`: none; 2 of 2 |
| W3. Chats moved to another machine by an older version had the whole brief as the user's words | 1 of 1 | `5be604353`: 2 of 2 right |
| W4. Whose words a first message is: wrong after a revert, and for tasks by Juno, on a linked machine and in a fork | 2 of 2 each | `5be604353`: 2 of 2; `d73d45fe6`: 1 of 1 |
| A subagent's file that could not be read for a moment kept its parent's chat out of searches | 2 of 2 | `5be604353`: 3 of 3 found after 4.3 s |
| The start of a deleted task stayed in the hub's `agent-launches.json` while a fork of it was there (new in `5be604353`) | `5be604353`: 2 of 2 | `d73d45fe6`: nothing left, 2 of 2, also after a restart |

## Round 2's findings

| Finding | Now | Runs |
|---|---|---|
| M1. A typed message is missed when it begins like one of ours | fixed | 15 forms of round 2 and 8 more, 7 of 7 providers: live, killed, indexed |
| M2. A subagent's words from before `/clear` | fixed; its chat opens too | 6 of 6 sessions |
| S1. Hand-over texts found as the user's | fixed, with W3 also for old chats | switch 1, brief 1, move 2 |
| S2. `/clear` on main | open, being fixed elsewhere | 8 of 10 chats lack a part |
| S3. Terminal: the opened message leaves the screen | fixed | 38 of 38 |
| S4. Same words in a subagent's chat | fixed in both apps | terminal 156 of 156, desktop 33 of 33 |
| S5. A chat deleted in the moment of a resume comes back | fixed | 58 of 58 times that the delete won (320 tries) |
| S6. Old deleted text in `state.db` | fixed at an update; a gap after going back (B1) | 12 of 12 |
| S7. Quitting during the rewrite loses messages | fixed | 25 stops, 4,389 messages, none lost; real `serve` 3 of 3 |
| S8. Codex's folders make looks slow | fixed, see "Speed" | |
| S9. A subagent's words from a turn that was taken back | written down as a limit | |
| S10. `list_resumable_sessions` shows a deleted chat | fixed for sessions Workspacer started | 9 of 9 |
| S11. Search inside one chat is slower | less than you think, see C1 | |
| Minor: looks that queue up | fixed | 1 of 1 |
| Minor: an agent's task as the user's words | fixed, with W4 | |
| Minor: `/m-next`'s deleted chat | fixed | 26 of 26 |

Opening a match as in round 1, as a check against going back: terminal 72 of 72, desktop 42 of 42.

## A. Search misses or shows something wrong without saying so

**A1. A chat whose own file could not be read during one look is left out of the next ones.** Should fix, or write down as a limit.
- Steps: a stopped chat. Its file cannot be read while a search looks at it. Then the file is right again, and the chat goes on in a terminal outside. Search the new words.
- Happened: not found in 45 s, and `incomplete` is not set. It ends when somebody opens the chat or with the next import of all, which a search asks for five minutes after the last. Session history names the chat meanwhile.
- Should: looked at again with the next search, or `incomplete`.
- Runs: `5be604353` 2 of 2. `46100a6b3` 1 of 1, so it is not new.
- Cause (read): `bring_up_one` returns at once for `ImportNote::Failed` (`services/claudemon/src/daemon/chat_import.rs:629`). The subagent case got a note of its own; this one did not.
- Script: `providers/prov_mainfail.py`

**A2. A Claude chat with a `/clear` on main lacks a part.** Known, being fixed elsewhere.
- 8 of 10 chats, search silent. From main to this version there is no second session any more (0 of 2). Going back to main and forward again still makes one, and its messages are found twice (2 of 2).

**A3. A deleted Claude chat that had a `/clear` comes back in History's list of conversations from outside.** Should fix, not new.
- Steps: a message, `/clear`, another message, end, Delete from History. Look at the list of conversations from outside.
- Happened: what came after the `/clear` is listed with its first words, also after a restart. Before the delete it was not listed. Search does not find it.
- Should: not listed. A deleted chat without a `/clear` is not.
- Runs: 3 of 3 on `419839098`, 1 of 1 on `5be604353`. `46100a6b3` does it too; main lists it even before the delete.
- Cause (read): the list checks only the id the hub started (`services/hub-rs/src/services/sessions/outside.rs:348`). The conversation after a `/clear` has another.
- Script: `deletes/fordir3.py`

Small, all rare:
- **Your own words in the middle of a pasted report, summary or move message** are not found. A message that is only `<skill>…</skill>`, or one of the other listed tags, is not found either, though the chat shows it (seen on `419839098`, and the rule is still there).
- **Terminal: a match that a revert took back,** opened from an old list, shows another place without a word (2 of 2). Search itself no longer lists it.
- **`/m-next` finds a subagent's message by its time.** In a file without times it opens an earlier message with the same words (4 of 6). No agent is known to write such files.
- **Retyping the exact words of a task** after taking it back counts them as the agent's.
- **Old Codex files without events, and odd Claude command rows,** can show a provider's text as the user's message. Only seen with rows written by hand.

## B. Data at risk

**No way to lose a saved chat was found, and no deleted chat comes back to search.** What is left is about traces and a hard kill:

**B1. Going back to an older version and deleting there is often not noticed afterwards.** Should fix, small.
- Steps: run this version, then main. Delete some chats there. Run this version again.
- Happened: `state.db` is not written anew, so text that the older SQLite left would stay.
- Runs: not noticed in 156 of 160 and in 255 of 263 short uses without running agents. With running agents it was missed 1 time in 62.
- Real harm is unlikely: main left no text in those 263 uses, and no run ended with real text left. Planted text did stay. A first update is not affected.
- Cause (traced): SQLite puts its version into the file only when page 1 is written (`services/claudemon/src/store/compact.rs:87`). A trigger that notes the delete would work, as older engines run those too.
- Scripts: `deletes/header.py`, `rollback/hole.py`

Small:
- **A `state.db` with more than 100 MB in use is not cleaned,** and only the docs say so.
- **`chats.db` is not written anew after an older version.** One to six three-character pieces of a chat deleted there can stay in the index (6 of 62 runs). No text was found.
- **A stop during the rewrite of a big file, then `kill -9` one second later,** loses the last second of messages (5 of 5). Not compared with a kill at another time. Calling `stop_rewriting` before the agents are ended would shorten the stop (at worst 10 and 16 s).

## C. Everything else, for later

**C1. Search inside one long chat is about 50% slower than in PR 3, not 9 to 22%.** You accepted the smaller number, so please look at this one again.

| Word searched in a chat of 60,000 items (126 MB), median of 9, two runs each | PR 3 | `5be604353` |
|---|---|---|
| `needle` | 522 and 526 ms | 794 and 790 ms |
| `session` | 488 and 472 ms | 712 and 712 ms |
| `zzqxv` (nowhere) | 498 and 455 ms | 656 and 710 ms |
| `session store` | 567 and 529 ms | 800 and 834 ms |
| `"session store"` | 565 and 549 ms | 873 and 890 ms |

- `46100a6b3` was a little slower still: 943 ms against 872 ms over a mix of words. In a chat of 409 items it is 12 ms against 9 ms.
- Likely cause (read): the new short way is for texts that are all ASCII (`all_in_text`). In this data 22% of the items have another character, such as a long dash, and agents write many of those.
- It matters only in very long chats. Scripts: `speed/findq.py`, and `speed/find.py` in round 2's folder

Small, none new unless it says so:
- Desktop: after Escape in a subagent's chat, Ctrl+K can do nothing while the machine is busy, and the next letters act as shortcuts.
- Desktop: in a long subagent's chat, the first "previous match" jumps to the end; the second time it is right. It holds the last 2,000 rows of such a chat and says so beyond that.
- Terminal: scrolling down to the end does not follow new messages.
- A session from the user's own terminal that Workspacer only watched is still listed after its delete.
- A file left out after two crashes does not get its extra try at a resume once an older version has run. The chat says why it is missing. (new, read)
- Once, at load 30, a search ended with "call timed out". It did not come back in about 23,000 searches. It was an error, not a silent miss.

## Speed

2,000 sessions, no other load, `5be604353`:

| | `46100a6b3` | `5be604353` |
|---|---|---|
| A search that looks at 300 chats, p50 / p95 | 166 / 234 ms | **74 / 88 ms** |
| One right after it, p50 / p95 | 21 / 26 ms | 20 / 23 ms |
| Checks of Codex's folders in one look | 36,421 (round 2) | **426** |
| With 25 agents answering: looks, p50 | 610 ms (round 2, busier machine) | 126 ms |
| `importing` without a reason, 25 agents answering | 11 of 40 (round 2) | 0 of 40 |

The first number for `46100a6b3` was 237 ms in round 2; the data is made anew each time.

**Answers and saving are not slowed.** 24 agents answering, without and with a search every 0.3 s, two rounds: a turn takes 1,319 and 1,325 ms without, 1,337 and 1,302 ms with.
From sending to `chats.db` it is 230 and 231 ms without, 214 and 204 ms with. No search said `importing`.

## What held up

- **The index after turns are written again, moved or removed:** 895 random changes over the providers with 90 `kill -9` (kills in a turn, reverts, rewinds, forks, `/clear`, resumes, outside turns, deletes). Each time the index was compared
  with the messages and with a fresh index, and was right. The checker found all four faults that were put into copies to test it. The 195 changes on `5be604353` were without OpenCode.
- **Text Workspacer writes:** 2,016 fleet messages and 516 updates with hostile content, every version of the templates in git, and hub messages sent to all 7 providers: none is the user's after the fixes.
- **Find in a chat against search:** 800 queries, no difference. New index formats: no silent miss while they are made, same answers as a fresh index.
- **Both rewrites:** `kill -9` in the one of `state.db` 42 of 42, in both at once 42 of 42. Full disk 4 of 4. Two engines on one folder, and older engines on a file that waits for its rewrite: fine. 583 of 583 hooks saved meanwhile.
- **Deleted text:** 33 more runs of the raw-byte scripts on this round's builds: nothing left.
- **Codex's folders during looks:** files archived, compressed, removed and put back, and a day folder renamed: old words always found, no wrong lasting note of `gone` or `empty`. On `419839098` such moves led to A1's state in 2 of 2 runs, on `5be604353` in 0 of 3. I cannot explain the difference.
- **Going back to main and forward:** 70 random rounds (47 with main), kills included. Every chat was whole, in order and not doubled, everything was found within 5 s, nothing deleted was found. The rounds with main ran without `/clear` (A2).
  The real `workspacer serve` with main: no fault after a clean stop. After a kill at high load OpenCode started too late on main, and the chat said so.
- **Storms and races:** 20 and 24 running sessions, 1,557 turns, 48 rounds of stop, resume, search, import and delete at one moment: nothing lost, no hang.

## Not tested

- The real `claude` and Antigravity, macOS, Windows, power loss, real bad disks.
- A Codex chat begun during a look, except within the storms. A clock that jumps.
- Real pull requests and tickets, schedules, and what plugins send.
- A kill exactly inside the `VACUUM` of `state.db` after going back to main was not seen for certain; without going back it was.
- Quitting the desktop app itself during a rewrite (`workspacer serve` was). The desktop app built from the last two commits: its code is the same as in `419839098`.
- `d73d45fe6` only for the deleted task and for whose words a first message is.

## Running the scripts

As in round 2 (`scripts/chat-search-review-2/REPORT.md`). Scripts that did not change since are only there. `kit/standin-claude.py` is the Claude stand-in with subagents.
