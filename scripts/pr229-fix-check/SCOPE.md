# The findings, sorted for #229

The states below are those of `7a6f29bd3`. Since then: all of sections 1 and 2 are fixed on `9928bfad6`, but for S-A (new) and the sessions an older engine cleared; see part 3 of REPORT.md.

#229 is to fix what it broke itself (against `27cf9aa59`, main) and what loses chat history or gives it to the wrong session. Everything else is for a later pull request.
Numbers P and C are from REPORT.md, H and B from the check of `7a6f29bd3` (see there, part 3). "Main" says what `27cf9aa59` does.

## 1. Regressions against main

| | What | Main | State on `7a6f29bd3` |
|---|---|---|---|
| P1 | Codex: an interrupted command stands twice after a restart | 0 of 3 | open, Codex half to come |
| P2 | Codex: a fork made in a turn gets the turn twice | 0 of 12 | open |
| P3 | Codex: going back puts calls behind the answers, and M1 after the first message was taken back | 0 of 6, 0 of 1 | open |
| P4 | Codex before 0.155: a turn taken back outside stays | 0 of 1 | open |
| P5 | Codex counting from `call_0`: calls of one turn in another | 0 of 1 | open |
| P7 | Claude died in a call: its result behind the next answer | 0 of 3 | fixed, 15 of 15 |
| - | Codex: a message only the rollout had takes no reaction | 0 of 1 | open |
| - | Codex: the compaction mark twice | 0 of 1 | open |
| - | Codex: an interrupted command still running at the restart lacks its result | 0 of 1 | open |
| - | chats.db can't be used and the chat is over 5,000 items: it ends in old messages | 0 of 1 | open |

| P10 | Codex: results of background commands twice | 3 of 3, gone after a restart; here it stays | open |
| P11 | Codex: a background command that ends during an answer cuts it in two | 2 of 2, whole after a restart; here it stays | open |
| B2 | Claude: the second API error of one turn lost when the engine is killed between them | 0 of 1 | open |
| B3 | Claude terminal: a slow call's result stands elsewhere than in the file | 0 of 1 | open, new there |

Main reads Codex's and Claude's own files again at a start, so what it shows wrongly is right after one. A saved chat keeps it. So P10, P11 and B2 are older faults in the code, but the lasting harm is new.

## 2. History lost, or given to the wrong session

| | What | Main | State on `7a6f29bd3` |
|---|---|---|---|
| P6 | Codex: over 20,000 items since the last finished turn, the oldest are deleted | not run | open |
| P8 | Codex fork whose packed beginning can't be unpacked: its own words lost | 0 of 1 | open |
| P9 | Codex: after a resume whose import failed, the old words never come | not run | open |
| C1 | Claude terminal cleared over an update: the resume goes on in the wrong conversation | not run | fixed, 10 of 10 |
| C2 | Claude: the error of a failed turn lost when both are killed | 0 of 20, window not checked | fixed, 22 of 22 in the app |
| C3 | Claude terminal: a rewind deletes another conversation's words | 1 of 1 wrong | fixed, 5 of 5 |
| H3 | Claude: one terminal's words in another one's chat after the update | | new there |
| H4, H5 | A hand-begun conversation hidden and deleted; a deleted one back | | new there, goes with the hiding |
| H6 | The terminal and an extra session point at one file: words in both, resume in the wrong place | words in both too (1 of 2); after the resume it shows only the first part, never a wrong order | `cb1d564` too |
| B5 | Two Claude terminals in one folder, back to an older version and forward again: one has the other's words | not run | open, 2 of 5; `cb1d564` 5 of 6 |
| B1 | Claude: wrong order from an import after an empty `/branch` | | new there |
| B4 | Claude: after `/branch`, `/rewind` there and `/resume` back, a message that was not taken back is gone | has it (1 of 1), but not what was said in the branch | open, on `cb1d564` too |

## 3. For later: older, and nothing is lost

- R1's rest, R7, R10, R11; a terminal that stays "responding" and takes no message; the known limits in REPORT.md.
- Claude terminals cleared in the same second under main, or beside a Claude begun by hand with hooks for every Claude: one has the other's words after the update. Main has stored the wrong file for that terminal and shows the same by itself: 8 of 13 cases on main and 8 of 13 on `cb1d564`, one run each (`hidden/same_second.py`). With two clears in a row it is chance, by which file main stored: 4 of 8 more runs wrong on main and 4 of 8 on `cb1d564`.
