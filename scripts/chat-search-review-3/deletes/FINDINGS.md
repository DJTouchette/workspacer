# Round 3, area `deletes`: deleted text, the two rewrites, sessions.forDirectory

Builds: **r3** = 419839098, **r4** = 5be604353 (between them `store/` changed only the index format and one note).
Each row says which one ran. Before: 46100a6b3 (head), fc653ee30 (fc), 4ef3b2c11 (pr3), 0efb48d3d (main). Release engines, debug hubs.
Scripts here (`source run.sh` first), results in `log/`. Machine loaded (5 to 34), times are rough. Agents in the engine tests are
the repo's stand-ins; in the hub tests Codex, Copilot and OpenCode are real, Claude is the kit's stand-in.
"Planted": words put into the unused middle of pages in use, with the header an older SQLite writes, so every run has
something to clean.

**No must-fix. Nothing in (A) or (B) below is a new defect of r3 or r4.**

## 1. Round 2 findings of this area

| Finding | Now | How checked | Build | Runs |
|---|---|---|---|---|
| S6 text older versions left in `state.db` | **fixed** at an update; a gap after going back: C1 | `backforth.py`: old, new, old, new, new, with 30 deletes, 5 agents (and an import) each time. The old one left text 3 times; after the next start of r3 none | r3 | main 4, pr3 4, fc 4: 12 of 12 clean |
| same, first start killed in its first 2 to 49 ms | fixed | `late.py early` | r3 | 40 of 40 clean after the next start |
| S7 quit in the rewrite of `chats.db` | **fixed** | `stoprewrite.py`: 5 agents talked to, SIGTERM at the temp file, the log, the end, after it. 516 MB and 1.47 GB | r3 | 0 messages lost in 25 stops (4,389 sent). Slowest stop 10.4 s and 15.5 s. Head lost some in 4 of 4 |
| same, in the real `workspacer serve`, 516 MB | fixed | `servestop.py`: SIGTERM while the temp file grows; 1,351 messages sent | r4 | 3 of 3, none lost, stop in 3.8 to 4.3 s |
| S10 `sessions.forDirectory` / `list_resumable_sessions` | **fixed** for sessions Workspacer started; others: C2, C3 | `fordir3.py`: claude plain, resumed, in a terminal, hub killed, deleted on main and then updated; codex plain, resumed, deleted on main; copilot. Also outside, recent, history, search, four MCP tools, and after a new start. The chat beside it is still listed | r3 | 9 of 9 |

The raw-byte deletes once more:

| Script | Build | Result |
|---|---|---|
| `mixdel.py`: import, 6 agents and 24 deletes at once | r3 | 10 of 10 clean (240 chats, 3 runs with kill -9) |
| same | r4 | 3 of 3 clean (72 chats) |
| `deletes.py importing` | r3 | 10 of 10 clean |
| `deletes.py streamed` | r3 | 10 of 10 clean (30 rounds). main, same script: text left in `state.db` in 8 of 8 |

Again quickly on r4: both rewrites with 12 kills (12 of 12 same), a damaged index (2 of 2 mended), `fordir3.py` claude and codex (2 of 2).

## 2. Findings

### (A) Search misses or shows something wrong without saying so
None.

### (B) Data at risk
None new. Written down for completeness: a SIGTERM during the rewrite that is followed by kill -9 one second later still loses what was
said in the last second or so (2 to 13 messages with 5 agents at full speed, 5 of 5, r3; not compared with a kill without a rewrite; `stoprewrite.py ... kill`). The engine first ends its agents and only then
calls `stop_rewriting` (`daemon/mod.rs:465`, `:469`), so the rewrite goes on meanwhile: of 25 stops only 1 (1.47 GB) was in time to
interrupt it, the others waited for its end. Calling it first would make the stop shorter. Head: same (read).

### (C) Everything else

**C1 (should fix, small). Going back to an older version and deleting there is often not noticed.**
- Steps: `header.py NEW mid OLD RUNS DELETES`: r3 has written `state.db`; main, pr3 or fc is started, deletes 1 to 25 chats, stops; r3 again.
- Happened: the file's header still says SQLite 3.55, so no rewrite is asked for. Without running agents 156 of 160. With 1 to 5 agents 0 of
  50, but once in `backforth.py` (fc, 5 agents, 1 of 12). `late.py log`: words planted in the file were still there after two starts.
- Should: be rewritten, as after an update.
- In one of these 160 runs the old one left text in `state.db`, and that went without a rewrite. So real leftovers need bad luck on top. The first update is not affected:
  there the header is always the old one (12 of 12).
- Cause (traced with the header and the log): in WAL mode SQLite writes its version into page 1 only when page 1 is written at all, that is when the
  file grows, shrinks or its free list changes. `is_of_older_sqlite`, `store/compact.rs:87`. A trigger on `sessions` that adds the note would be
  run by every older engine, as `chats.db` does for its index.
- Before: head has no rewrite at all.

**C2 (should fix, not new). A deleted Claude chat that had a `/clear` comes back as a conversation from outside.**
- Steps: `fordir3.py claude:clear`: message, `/clear`, another message, end, Delete from History. Then `sessions.outside` (History's list of conversations from outside).
- Happened: what came after the `/clear` is listed with its first words: `"title": "firstpapaya afterclear SAY more"`, also after a restart. Before the
  delete it was not listed. 3 of 3 r3, 1 of 1 r4. A plain deleted chat is not listed.
- Should: not be listed, as the rest of that chat.
- Cause (read): `taken` and `deleted` ask only for the id the hub launched (`hub-rs/src/services/sessions/outside.rs:348`, `:355`, `:393`). The conversation after
  a `/clear` has an id of its own, which is known only while the session's row is there.
- Before: head the same; main lists it even before the delete (1 run each). Checked with the stand-in only.

**C3 (minor, not new). A session from the user's own terminal that Workspacer knew from its hooks is still shown after the delete**, in
`sessions.outside` and `list_resumable_sessions`, with its first prompt. `foreign.py`, 2 of 2 r3, head the same. It is the user's own conversation, so it
may be meant so, but then Delete from History does not make it go from that page.

**C4 (minor). Above 100 MB in use `state.db` is not rewritten and nobody is told.** With 158 MB: three starts, no rewrite, no write, no log line, the words stay
(`statemore.py big`, r3). It is in the docs of the module only. Once the hooks are trimmed it is done at the next start (`shrinks`, 1 of 1).

**C5 (minor). `chats.db` is never rewritten for what an older version left.** After main or pr3 deleted chats in a file with an index, 1 to 6 index pairs (three-character
pieces, no text) of one chat stayed, for good: 2 of 25 runs each with 25 deletes, 2 of 12 in `backforth.py`. No text of a deleted chat was found in `chats.db` in
8 `streamed` runs of main (120 chats deleted; `state.db` had some each time); round 1 saw it once in 7 with fc.

## 3. What held up

| Test | Build | Result |
|---|---|---|
| kill -9 in the rewrite of `state.db` (77 MB): in the first 120 ms, temp file, log, log full, end, after (`killstate.py`) | r3 | 42 of 42, `integrity_check` ok, all sessions and 70,000 hooks the same. Done once in the end, planted words gone, unused bytes all 0, not done again at the next start |
| same, with a damaged index in `chats.db` too, so both rewrites | r3 | 30 of 30, all chats the same as well |
| SIGTERM in the rewrite of `state.db` | r3 | 8 of 8, stop in 0.4 to 1.2 s, the rewrite ends first |
| Disk full: 20 MB free; both rewrites with 2, 20 and 120 MB free | r3 | 4 of 4: one try per run of the engine, said in the log, usable (at 2 MB a new agent and a delete are refused with the reason), done at the next start with room, nothing lost |
| Older engine on a file with `rebuild_due` in it: main, pr3, fc, head | r3 | 4 of 4: start, delete and save; the note stays; r3 then rewrites |
| Two engines on one folder | r3 | both rewrite, sound, nothing lost |
| The app in use meanwhile (hooks, sends, History, new agents) | r3 | 3 of 3: the start does not wait (0.13 to 0.18 s). The rewrite took 0.5, 0.8 and 1.5 s; the slowest request took 1.4 s. 583 of 583 hooks saved |
| `state.db` read by another program during it | r3 | 1 of 1: the words go once it has left and something is written |
| `state.db` new, empty, header 0, damaged page, no database, 56 bytes | r3 | new, empty and header 0 fine. A damaged page: starts, no rewrite, says so once per hour and start. No database: the engine does not start and says why, the file is left |
| After an interrupted rewrite of `chats.db` | r3 | the next start finished it in 20 s (1.47 GB) |

Two things looked like defects and are not: "database disk image is malformed" at the end of `log/after_main.txt` comes from my own process,
which had the file open from before (a new process says ok, `log/after_main_r4.txt`); and `late.txt` stops at the case `table` because that folder had no
hooks (done again in `late_table.txt`).

## 4. Not tested
- macOS, Windows, power loss, slow or real bad disks.
- Quitting the desktop app itself in the rewrite (read: it waits for the engine's end). `workspacer serve` was run.
- Going back and forward with r4 itself; r3 was used (`compact.rs` is the same file).
- Real Claude, so C2 with its real `/clear` files.
