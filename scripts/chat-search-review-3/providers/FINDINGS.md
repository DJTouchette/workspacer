# Providers, round 3

Builds: **r3** = 419839098, **r4** = 5be604353, **head** = 46100a6b3 (round 2). Debug hubs; the release engine for the many-session runs and for making fresh
indexes. Codex, Copilot, OpenCode, Pi and OpenCode over ACP are real CLIs with the fake model. Claude and Antigravity are stand-ins (`bin/claude` is mine).
Logs: `log/` for r3 and head, `log/r4/` for r4. Run: `BINV=r3|r4|head ./run.sh <log name> <script> [args]`.

**No must-fix. One finding is open: a small silent miss that head has too (N2).**

## 1. Fixed or not

| Finding | Now | Build | Runs |
|---|---|---|---|
| M2: a subagent's words from before /clear | Fixed. Found while it runs, killed, stopped, without `chats.db`; its chat opens | r3 | 6 of 6 sessions (3 stream, 3 terminal) |
| S5: a chat deleted at the moment of a resume comes back | Fixed. Delete won and the resume was refused: gone from search, reading, History and `chats.db`, also after kill -9, an import and a restart | r3 | Codex 25 of 25 (128 tries), Claude 32 of 32 (128), Antigravity 1 of 1 (64) |
| S5, resume succeeded (also with the delete first) | Search says what the chat says, now and after restarts | r3 | 103 Codex, 96 Claude, 63 Antigravity |
| Minor: false `importing` after 40 searches at once | Fixed. None, and none later | r3 | 1 of 1 |
| S2 of round 1: words of a running session's subagent | Still good, at most 0.23 s | r3 | Claude 30 of 30, Codex 5 of 5 |
| N1 (below) | Fixed | r4 | 3 of 3 |

## 2. Findings

### (A) Search misses something without saying so

**N1. A subagent's file that could not be read for a moment kept its parent's chat out of searches. New in r3, FIXED in r4.**
- Steps (`prov_childfail.py`): a stopped Claude session. Its subagent's file has no rights, or a folder is in its place, while the session is looked at. Then all is as before, and
  the chat goes on in a terminal outside. Search the parent's new words.
- r3: not found in 45 s, `incomplete` unset (2 of 2); in a longer run found after 74 s, with the next import of all. head: found after 3.4 s (2 of 2).
- r4: found after 4.3 s (3 of 3). `/chats/import` names the session and the reason while the file cannot be read, and the entry goes by itself once it can.

**N2. The same with the chat's own file. Should-fix or a limit to write down; not new.**
- Steps (`prov_mainfail.py`): the chat's own file cannot be read during one look. It is put right, and the chat goes on outside.
- Happened: the new words are not found in 45 s, `incomplete` unset. Opening the chat, or the next import of all, ends it. A search asks for that one 5 minutes after the last.
- Should: looked at again with the next search, or `incomplete`. Session history does name the chat meanwhile.
- Runs: r4 2 of 2, head 1 of 1.
- It also came up by itself when Codex's files were moved while searches ran (`prov_look.py`): r3 had such notes in 2 of 2 runs (4 chats, 267 moves), and in one of them a chat
  was not found 40 s later. r4 0 of 3 runs (422 moves), head 0 of 3 (408). I have no explanation for the difference; the three commits between do not touch it.
  Real moves are far rarer than these, several a second.
- Cause (read, and the notes of `/chats/import` fit): `bring_up_one` in `w/r4/services/claudemon/src/daemon/chat_import.rs` returns at once for `ImportNote::Failed`.

### (B) Data at risk
Nothing found.

### (C) Everything else
Nothing new. Known limits seen again on r3: a stopped chat that goes on outside is missing for 0.5 to 4.4 s (15 of 15); a Claude stream continued in a second terminal until ours ends (5 of 5).

## 3. The index after changes

`idx_check.py` reads `search_chats`, `search_parts` and `search_index` by my own decoder: rows of nothing, items out of their part, `upto` and `seq`, and for each plain ASCII message exactly its
pieces. I broke copies in four ways to test it, and it told each time. `prov_index.py` changes chats at random and checks when it is quiet. Every few rounds, and at the end
before and after a kill -9, a second engine indexes a copy without search tables; all pieces and the answers to every word ever said are compared.

| Build | Random changes | kill -9 | Kinds | Result |
|---|---|---|---|---|
| r3 | 700 in 7 runs | 71 | Claude and Codex (both modes), Copilot, Antigravity, Pi, ACP, OpenCode; two runs with long messages, up to 12 parts | index right each time |
| r4 (FORMAT 4) | 195 in 3 runs | 19 | the same without OpenCode; one run with up to 18 parts | index right each time |

Changes: turns, bursts, tools, messages into a running turn, reverts, rewinds, forks, turns outside, /clear, /compact, stops, resumes, deletes, imports, restarts, kills in a turn.
No search found text that its chat does not have, and none missed text that it has.

The logs have `FAIL` lines on r3 that are the script's, each looked into: sessions my script had lost count of when a kill -9 cut its call (`idx-a`, `idx-b`, `idx-big2`);
one word whose two answers were the same when asked again (`idx-b`); a copy that read a Codex file from before a revert, as it did not know the thread (`idx-d`); a chat still being
written (`idx-big0`). All were mended but the copy's, and r4's runs have none.

## 4. What held up (r3)

- **Looks:** 16 Codex chats while files were archived, deleted and put back, compressed, and the day folder went and came back. Old words always found, no `gone` or `empty` left. During a first import 12 of 12 came through.
- **Storms:** 2 runs, 20 and 24 running sessions, 1,557 turns, 347 searches, 12 deletes. Nothing lost, doubled or out of order, also after a kill. At rest no search said `importing`; on head every one did, in two of three storms.
- **Same moment** (stop, resume, search, import, read, delete): 48 rounds, Claude in both modes and Codex. No hang, no lost message.
- **Round 1 and 2 scripts:** edge, cut, outside, pty, /clear and delete for Claude and Codex: no defect.

## 5. Not tested

- Real Claude and real Antigravity. A clock that jumps. A Codex chat begun during a look was only tested as part of the storms and of `late-codex` (subagents), not aimed at.
- On r4 only N1, N2, the looks and the index were run. All else is from r3.
- The stand-ins were not updated to r3's `agents.py` (its `/resume` in a terminal is not tested here).
