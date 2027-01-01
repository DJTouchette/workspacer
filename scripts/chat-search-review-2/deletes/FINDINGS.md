# Round 2, area `deletes`: deleted text, damaged index, the rewrite of the file

Commit 46100a6b3 (head), release engine. Compared with fc653ee30 (fc), 4ef3b2c11 (pr3), 0efb48d3d (main).
The machine was loaded (load 5 to 30), so times are only rough. Results are in `log/`, the scripts beside this file.
`source run.sh` first. "Marks" are words and private characters that only the deleted chats say; "pairs" are
the index's numbers for two such characters next to each other. Besides marks, every byte that no row uses
(gaps, free blocks, free pages, ends of overflow pages) was checked to be 0.

**No must-fix found.**

## 1. Round 1 findings

| Round 1 | Now | How checked | Runs |
|---|---|---|---|
| Text of a deleted chat stays in state.db / chats.db | **fixed** for what head deletes; what an older version left stays, see S1 | `mixdel.py`: import, 6 streaming agents and 24 deletes at once; whole data folder, temp folder and the unused bytes of both files searched | 0 of 22 runs left anything (528 chats; 8 of the runs with kill -9 and a new start). fc, same script: text in 1 of 6, old index bytes in 6 of 6 |
| same, round 1's own scripts | fixed | `deletes.py importing`, `deletes.py streamed` | 0 of 20 and 0 of 20 (60 rounds) |
| SQLite version | 3.55.0 | bytes 96-99 of files written by the engine (3055000); the source id in `claudemon` and in `workspacer-rust` is 2026-12-07 c63252be, and both lock files have libsqlite3-sys 0.41.0 | - |
| Index pages damaged, then a chat deleted: marks stay in `search_index_old_1` | **fixed** | `damage.py`, two sizes: the old index is gone, file sound, unused bytes all 0, after 2 to 12 s | 16 of 16 damaged indexes that were noticed (damage nothing has touched yet is not noticed: 4 runs, nothing missed). fc keeps it for good: 4 of 4 |
| `search_index` emptied by hand: finds nothing, silently | **fixed**, if all of it is emptied. Partly emptied: M1 | `hollow.py`, `odd.py empty` | 2 of 2 |
| Another program holds chats.db > 2 s at the first start | **fixed** | `faults.py locked` on saved, not yet indexed chats: chats usable, new message saved, indexed by itself about 30 s after | 1 of 1 |

The delete answers after the log was emptied: the last `TRUNCATE` came 0.01 to 0.2 s **before** the reply (22 of 22),
so the looks at once, at 1 s, 5 s, after the stop, after kill -9 and after the next start were all clean.
After some clean stops a `chats.db-wal` of about 5 MB is left (10 of 22). It holds only chats that are still there.

## 2. New findings

### Should fix

**S1. Text that an older version left in `state.db` stays after the update.**
- Steps: `leftovers.py OLD HEAD files N`. OLD deletes 61 chats; then head starts twice and deletes one more.
- Happened: first prompts of deleted chats were left by main in 2 of 3 runs, by pr3 in 3 of 4, by fc in 2 of 4. After
  two starts of head they were still there in 1 of 2 (main), 2 of 3 (pr3), 2 of 2 (fc). A few went by chance, when
  SQLite wrote that page again. No chats.db text was left in these runs (round 1 saw it once in 7).
- Should: main is what people have, and it leaves such text. `state.db` is small, so one `VACUUM` at the first start would
  end it. `store/compact.rs:296` has one already, but only for a file with much free space. Read, not traced.
- fc: same (run). main: leaves it itself (run).

**S2. Quitting while a big file is written anew loses what was just sent.**
- Needs: a damaged index, a big chats.db (1.47 GB), and a quit (SIGTERM) in the 8 to 12 s the rewrite takes.
- Steps: `SOON=1 live.py HEAD giant stoplast`: 5 agents are talked to; SIGTERM when the rewrite's temp file is over 100 MB.
- Happened: the stop takes 9 to 11 s, the log says "the engine stops with something of its chats not saved", and 2 to 4
  messages that were answered with 200 are in no chat after the next start. 4 of 4 runs. Copilot each time; Pi, OpenCode
  and Claude too in some. Example: `LOST: {"copilot": ["saidcopilotn149"], "pi": ["saidpin151"]}`.
- Checks: same quit without damage 0 of 3 lost. File of 516 MB 0 of 3 lost (the rewrite ends within the 5 s the stop waits).
  kill -9 in the rewrite 0 of 1 lost (agents go on and are picked up again).
- Cause (partly traced: the log line and the time; the lock is read): `drop_old_indexes` runs under the writer's lock
  (`session/conversation/search.rs:839`, `store/chats/index.rs:886`), and the stop waits at most 5 s (`CHATS_LIMIT`,
  `daemon/mod.rs:479`). Interrupting the VACUUM when the engine stops would do: `search_rebuild` makes the next start do it.
- fc: does not rewrite the file (read), so no.

**S3. Agents can still see the first prompt of a deleted Claude chat.**
- Steps: `COV_BIN=... fordirectory.py`: a Claude chat (stand-in), ended, deleted from History, then `sessions.forDirectory`
  for its folder, which is the MCP tool `list_resumable_sessions` (`hub-rs/src/mcp.rs:225`).
- Happened: the chat is listed with `"summary": "firstpapaya secret SAY saidquince done"`, also after a restart. History, recent,
  search, outside and the transcript do not have it.
- Cause (read): it reads Claude's own transcripts, which a delete leaves by design, and does not leave out deleted sessions,
  as `sessions.outside` does. No app uses it, only agents. 3 of 3 runs. fc and main: same (run, 1 each). So it is not new. Codex and Copilot: not listed.

### Minor

**M1. An index that lost only some of its rows misses silently, for good.** `hollow.py`: all rows but one, the rows of one
chat, of one part, all of `search_parts`, or its rows of one chat deleted by hand. The chat is not found, `incomplete` is
null, also after a second start. 5 of 5 cases. `is_hollow` (`index.rs:190`) only sees a fully empty table. Losing
`search_chats` rows mends itself. Only made on purpose: pages and single 512-byte sectors that were damaged never gave a
silent miss (`sectors.py`, 3 runs of 520 searches; `damage.py`). fc: same (run).

**M2. Rewrite failed (disk full), then a chat is deleted: the reply says all is gone, pieces stay.** `full.py HEAD mid 20` and
`90`: the old index is already taken off the list, so `clear_old` (`index.rs:235`) finds nothing to clear and there is no
`chat_left`. 8 pairs of the deleted chat are still in chats.db. They also stay once there is room again, until the next
start; then clean. 2 of 2. Pieces of three characters only, no text. `old_dropped` is set before the try
(`search.rs:837`). fc: says `chat_left` and keeps them for good (run).

**M3. The rewrite needs about twice the file's size free, not once as the doc says** (claudemon-chat-store.md: "as much free
space as the file has"): once for the temp file, once for the log, when both are on one disk. A 69 MB file with 90 MB free
failed (1 of 1). Seen: log 511 + temp 503 MB for a 516 MB file.

**M4. Deleting or resuming a chat waits for the whole rewrite.** Slowest delete 15.8, 11.7, 8.9 s, slowest resume 8.0 s (516 MB
and 1.47 GB; the slowest under load). Sending, opening, searching, History and new agents stayed under 1 s. fc: no rewrite.

**M5. state.db read by another program during a delete:** the prompt stays in state.db until 1,000 more pages are written,
another chat is deleted, or the engine stops. Nobody tries again, as is done for chats.db (`compact.rs:125`).
`statereader.py`, 1 of 1, still there 38 s after the reader left. fc: same (run).

**M6. Damaged page map or free list (not the index, not the chats):** no rewrite is tried, though one would mend it. Deletes
fail with `chat_left`, the health line says the file is damaged, searches say what they left out. No loop, nothing lost.
`damage.py ptrmap::30:zero`, `freelist::1:random`, 2 runs each. fc: same (run).

## 3. What held up (head)

| Test | Result |
|---|---|
| kill -9 during the rewrite, file 200 MB (`killrewrite.py`): while indexing 8, temp file 8, log growing 8, log full 7, at the end 7, after it 7 | 45 of 45: all chats and items the same. 15 full looks after: `integrity_check` ok, every chat found, deleted ones not, no row of nobody, unused bytes all 0 |
| kill -9 within 1.2 s of the new index being begun | 24 of 24, 8 full looks, same |
| kill -9, then read at once with another SQLite (`readafter.py`) | 30 of 30 sound |
| Chats' own pages and the index damaged at once (`both.py`: items leaf, internal, overflow, both item indexes) | 6 of 6: every chat that could be read before can be read after, unchanged. The rewrite fails once per start, no loop, new chats saved. With a damaged page of `chats`: the file is refused, left as it is, and the app says so |
| App used during the rewrite (516 MB and 1.47 GB; also with an outside reader, a second engine, kill -9) | 6 runs, about 1,300 messages sent: none lost, none twice, no deleted chat back, file sound. With the reader the log stayed at 667 MB until it left |
| Disk full in the rewrite (20 and 90 MB free) | usable, messages saved, one try per start and then no more writes. Done at the next start once there is room |
| Disk full while the index is made anew (4 MB free) | deletes are refused with the reason, goes on by itself once there is room, nothing lost |
| Killed in the middle, then fc or pr3 used (with 3 deletes and a new chat), then head again (`rollback_mid.py`) | 6 of 6: both start, nothing lost, all clean and found with head. Until then pr3 leaves pairs of chats it deletes in the old index (1 of 3) |
| Delete through the hub (`hubdel.py`: name, queued message, tool, briefs, search), all 7 kinds of agent | 7 of 7: no word in any file of Workspacer's, hub database, log or JSON, at once, after a stop and after a new start. The session's id stays in two files. `handoff_delete.py`: codex and copilot 53 checks each, 0 failed; claude 36, 3 failed: two are S3, one is the script looking for a real `claude` |
| kill -9 in a delete | 12 of 12: whole or gone |
| Round 1's `odd.py`, `faults.py` (20 kills while indexing), `deletes.py` | all as in round 1 or better |

Two things first looked like defects and were the scripts': "database disk image is malformed" after a kill came only
in a process that had the file open from before (a new process reads it fine), and `deletes.py reader` died of a mapped
log that was emptied (`reader_case.py` reads it instead).

## 4. Not tested

- macOS, Windows, power loss, real bad disks, network disks.
- SIGTERM in the rewrite in the real app with agents that are kept running.
- Leftovers of old versions in chats.db after an update (none came up in these runs); by SQLite's rules they stay too.
- Real `claude`; the live agents here were the repo's stand-ins (the hub test used the real Codex, Copilot, OpenCode and Pi).
