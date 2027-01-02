# Chat search review: speed, size, deleting, going back a version

Newest first: round 3, the full disk again, round 2, round 1.

# Round 3, the last: `2b71ebff1` (pull request #234)

**Nothing that must be fixed.** Engine built from the pull request's head, on Linux.

## Small, not in the way of a merge

**More memory than in round 2.** Same data, both builds on the same day:

| Most memory | `46100a6b3` (round 2) | `2b71ebff1` |
|---|---|---|
| First indexing of 1.46 GB (`bench.py ... index`) | 150 MB | 266 and 298 MB |
| Import of 1.35 GB and index (`upgrade.py`) | 217 MB | 372 and 390 MB |

`5e6338462` has it too (325 MB while indexing). It does not grow: 3,466 rounds of opening,
listing and searching stay between 138 and 189 MB, and 127 MB are left after 20 s of quiet
(`memgrow.py`). The cause was not found; fewer malloc arenas explain only a part (132-158 MB).

Still there from round 1: another program that holds `chats.db` for more than 2 s at a
start keeps saved chats away until the next one (also in `8f8d6ba2d`), and searches take
turns (4 at once: 302 ms for three common words, 88 ms for one alone in round 2).

## Fixed since round 2

- **Full disk:** the room is given back. 8 runs of `fulldisk.py` (0.2, 0.5, 0.8 and 1.5 times
  the file's size free; the temporary file on the same disk or another; ext4 and tmpfs): in
  7 the rewrite ran out of room, 4-52 MB were free after it, every delete worked, 21 of 21
  starts worked. In the eighth there was room enough. Nothing lost.
- **Search inside one chat** is as fast as in `8f8d6ba2d`: 60,000 items 0.45-0.67 s (there
  0.52-0.62), 20,000 items 0.16-0.29 s (0.17-0.21), 1,419 items 18-48 ms (17-24). Only two
  words that are in many messages still take up to twice as long in the smaller chats.

## Held up

- **`state.db` written anew after an older version (new, `statedb.py`, 87 MB):** under a second,
  some 5 s after the start; history answers within 360 ms meanwhile. 1.7 million deleted
  words in it before, 0 after. Killed 8 times in the middle: nothing lost, done at the next
  start. Without room: a warning, 20 MB stay free, done once there is room. A delete by
  `8f8d6ba2d` after that is noticed and the file written anew once more.
- **Deletes:** 0 bytes left in 4 import runs, 2 streamed runs, and all other cases (60 of 100
  neighbours, reader open, damaged index, while indexing). Killed 12 times: whole or gone.
- **`chats.db` written anew, 1.59 GB:** 8.8 s, the app as fast as before (p95 25 ms to send, 60 ms to
  search); only a delete waits. Killed 8 times (286 MB): nothing lost, integrity ok after.
- **First indexing** 31-34 s; **import** of 2,000 transcripts 52-55 s (53 s in round 2).
- **Searches:** mostly 25-30 ms p50 alone, 286 ms for the first with nothing cached; 37 / 111 ms
  (p50 / p95) while 8 agents write. 4.76 ms CPU and 13.2 KB per saved item (4.44 and 11.5).
- **60,000 items:** sending 7-10 ms.
- **Going back** to `8f8d6ba2d` and `d86be390` and forward, killed while indexing (6 times), full
  disk, locked, read-only, missing tables, damaged pages, two engines: as before.

## Not tested

macOS, Windows, slow disks, power loss, real agent CLIs, the desktop app, the terminal client,
`/m-next`, linked machines; the hub not since round 1. `chats.db` or `state.db` from a released
version on a real machine.

# The full disk again: `5e6338462`

Only this case. It corrects round 2, which called it a must-fix. **It is not one: worth a
small fix.** The engine's failed starts came from a disk without a free byte, where
`8f8d6ba2d` does not start either. In round 2 a file of the test itself had taken the
last bytes.

**Steps.** `python3 fulldisk.py ENGINE HOME ROOM TEMP FS [fill]` (as root; HOME as in
round 2). The index is damaged, and ROOM times the size of `chats.db` (33 MB) is free.
The engine makes a new index, then writes the file anew and runs out of room. Then: a
message, a search, a delete, a stop, 3 starts on the disk as it is, and one with room.

32 runs, 15 on tmpfs and 17 on ext4, 28 of them on `5e6338462`. No chat and no message was
lost in any, and with room again the rewrite was done and the file sound.

| `5e6338462`, the rewrite ran out of room | Runs | Free after it | Delete | Starts while full |
|---|---|---|---|---|
| SQLite's temporary file on the same disk (0.5, 0.8, 1.5) | 11 | as before | works | 33 of 33 |
| On another disk (0.5, 0.8) | 7 | 0, the log of 15-27 MB stays | 500 in all 7 | 21 of 21 |
| Either, and then another program takes every free byte | 5 | 0 | 500 | 0 of 15 |

In the other 5 runs the rewrite had room enough.

| Every byte taken, no rewrite | Runs | Delete | Starts while full |
|---|---|---|---|
| `fc653ee30` | 2 | 500 | 0 of 6 |
| `8f8d6ba2d` | 2 | 500 | 0 of 6 |

**So both were partly right.** With the temporary file on the same disk, which is usual
(SQLite takes `TMPDIR`, else `/var/tmp`), that file runs out first and is removed: nothing
stays, and the next start tries again. With it on another disk, as with a `/home` of its
own, the log fills the chats' disk and stays, also after the next starts, which try again.
Messages were still saved and found.

**Worth fixing:** empty the log when the `VACUUM` in `drop_old_indexes` fails, as
`Db::rebuild_mostly_free` does for `state.db` ("it may have filled the disk"). Not tried.

# Round 2: `46100a6b3`

Compared with `8f8d6ba2d` as before. Most was run on `c92989a4c`, a few small engine
changes earlier. Run again on `46100a6b3` itself: deletes during an import and of streamed
replies, the rewrite with a full disk and with kills, indexing and quiet searches.

## Must fix (no longer: see the full disk again, above)

### The rewrite after a damaged index can fill the disk, and then the engine mostly does not start

New since round 1. `8f8d6ba2d` and `fc653ee30` do not have it. Rare: it takes a damaged
index and too little room. No chat is lost.

**Steps.** `ROOM=0.8 python3 rebuild.py full ENGINE HOME` (as root; HOME from
`gen.py saved HOME --chats 100 --mb 20`): 200 pages of the index are overwritten, on a
disk with 0.8 times the size of `chats.db` free. Start, and search until the damage is met.

**What happened.** The new index is made, then `drop_old_indexes` runs `VACUUM`. It ends
with "database or disk is full", and its log stays: 19 MB of `chats.db-wal`, 0 bytes free.
From then on a delete answers 500, and the engine mostly does not start again (5 of 6
starts, on both commits): "opening db at state.db: disk I/O error (4874)". With room again all is well, nothing lost.

**What should have happened.** As in `fc653ee30`: the same steps leave 19 MB free, the app
goes on, and a delete says `chat_left`.

**Why.** The rewrite needs about twice the file's size for a moment: 634 MB for 309 MB, so
about 3 GB for 1.5 GB. A look at the free space before it, and emptying the log
(`wal_checkpoint(TRUNCATE)`) when it fails, would do. Neither was tried here.

## From round 1

| Finding | Now |
|---|---|
| Text of deleted chats stays in the files | Fixed. 0 of 8 import runs (4 on each commit), before 3 of 4; the streamed runs and all other delete cases clean too. `rusqlite` 0.44 in the real build |
| Searching inside one chat is slow | Better: 0.9 s at 60,000 items (1.8 s in round 1, 0.54 s before search), 0.3-0.4 s at 20,000 (0.6-0.7 and 0.2), 26-50 ms at 1,419 (42-69 and 17-22). Not quite "as fast as before", and good enough |
| Words stay in a damaged index | Fixed: nothing left once the file is written anew |
| Index emptied by hand is not noticed | Fixed: rebuilt in 0.6 s, right results meanwhile |
| Locked at the first start after an update; searches take turns | As before |

Text that earlier versions left in `state.db` or `chats.db` stays until that file is
rewritten. The changelog says "leaves nothing", which is true of deletes from now on.

## Held up

- **The rewrite, 1.5 GB:** 7 s. Opening, sending and searching stay as fast as before it
  (p95 18, 12 and 57 ms); only a delete waits for it, 6.9 s. Killed 8 times in the middle
  (286 MB, on each commit): nothing lost, goes on at the next start, integrity ok. 32 runs with other
  damage and 4 restarts each: integrity ok after every one.
- **First indexing** of 1.46 GB: 26 and 32 s (33 s in round 1), most memory 143-172 MB.
- **Import of 1.35 GB** and index: 46.7 s, most memory 225 MB.
- **Searches:** quiet 20-37 ms p50, 88 ms for three common words; 286 ms for the first one
  with nothing cached; 35 / 105 ms (p50 / p95) while 8 agents write.
- **Cost per saved item:** 4.44 ms CPU and 11.5 KB (round 1: 4.45 ms and 11.0 KB).
- **60,000 items:** sending 6-10 ms, the newest page 8.0 ms.
- **Going back** to `8f8d6ba2d` and `d86be390` and forward: nothing lost but the deleted
  chat, all found within 10 s (but what `d86be390` never saved), integrity ok.
- **Killed while indexing (8 times), full disk without damage, locked, read-only, missing
  tables, damaged pages, two engines:** as in round 1.

## Not tested

As in round 1, without the last point. The hub was not run again at these commits.

# Round 1: `fc653ee30`

Reviewed: `fc653ee30`. Compared with `8f8d6ba2d` (before search) and `d86be390`
(before chats were saved). Round 1 of at most 3. Release builds on Linux, 4 cores,
15 GB memory; stand-in agents, no signed-in `claude`. Missed and wrong results are
the other review's.

Test data: 2,000 sessions, 2,704 chats, 595,843 items, all 7 kinds of agent,
1.46 GB `chats.db`; single chats of 20,000 and 60,000 items; 2,000 transcripts
(1.35 GB) not yet imported.

## Must fix

### 1. Text of a deleted chat can stay in the files

`8f8d6ba2d` has it too. Search did not cause it.

**Steps.** `python3 bench.py ENGINE HOME init` and
`python3 gen.py files HOME --chats 250 --mb 60` (250 sessions not yet imported), then
`python3 deletes.py ENGINE OLD_ENGINE HOME importing`: start the engine, and delete 40
chats with `POST /sessions/:id/forget` while it imports. Stop, and look for their
first prompts in the files.

**What happened.** One or two of the 40 deleted prompts are still in `state.db`, in
the unused part of a page of `sessions`. No row has them. They are still there after
20 s and after the next start.

| Engine | Runs that left text |
|---|---|
| `fc653ee30` | 3 of 4 |
| `8f8d6ba2d` | 3 of 4 |
| `fc653ee30` with the fix below | 0 of 8 |

It also happens in `chats.db`, less often. `deletes.py ... streamed` has 10 agents
write replies word by word and deletes half of them: in 1 of 7 runs on `fc653ee30`,
23 words of a deleted reply stayed, also after a stop. 0 of 5 runs on `8f8d6ba2d`,
which writes items the same way, so that is chance rather than a difference.

**What should have happened.** No bytes of it left, as `secure_delete` is there for.

**Cause.** The SQLite in use (3.46.0, from `rusqlite` 0.32). When it rebuilds a page
(`rebuildPage`) it leaves the old bytes in the page's gap, even with
`secure_delete=ON`. `sqlite_gap.py` shows it without the engine: 3.46.0 leaves text in
18 of 30 runs. Every newer one tried up to 3.54.1 does too; 3.55.0 blanks the gap and
leaves none.

**Fix.** Update to `rusqlite` 0.44 (`libsqlite3-sys` 0.41.0, SQLite 3.55.0; needs Rust
1.89) in `claudemon`, `hub-rs` and `native`. Checked here: the reviewed engine with
only those lines of 3.55.0 added to its 3.46.0. Not checked: a build with `rusqlite`
0.44 itself. What is already left in someone's files stays until the file is rewritten
once (`VACUUM`).

## Worth fixing

### 2. Searching inside one chat takes about three times as long as before

`8f8d6ba2d` does not have it. Steps: `bench.py ENGINE HOME long` (HOME from
`gen.py saved HOME --chats 200 --mb 60 --long 20000,60000`), `GET /sessions/:id/find?q=...`.

| Chat | `8f8d6ba2d` | `fc653ee30` |
|---|---|---|
| 411 items | 10-12 ms | 18-28 ms |
| 1,419 items | 17-23 ms | 42-69 ms |
| 20,000 items, 41 MB | 0.16-0.21 s | 0.58-0.73 s |
| 60,000 items, 126 MB | 0.54 s | 1.8 s |

Expected: about as fast as before. Likely cause, from reading the code: every
item, tool output included, goes through `fold` a character at a time
(`search_text.rs:30`). Plain ASCII text could take a short way.

## Small

- **Another program holds `chats.db` for more than 2 s at the first start after an
  update:** saved chats are missing and new messages stay in memory only until the next
  restart. The app says so. Same in `8f8d6ba2d`. Later starts cope.
- **Index pages damaged, then a chat deleted:** the chat's items go, but about 63 of 84
  marks of its text stay in `search_index_old_1`, also after the next start. The reply
  says `chat_left`. Not in `8f8d6ba2d`, which has no index.
- **`search_index` emptied by hand, the other tables whole:** every search finds
  nothing, `incomplete` stays `null`, and it is not rebuilt. Only made on purpose.
- **Searches take turns.** 8 at once through the hub: 929 ms p50, 1.4 s at worst; one
  alone 30-111 ms.

## Held up

**Deleting**

| Case | Result |
|---|---|
| 3 single chats | gone from the files in 0.5-1.0 s; the delete answers in 15-25 ms |
| 60 of 100 neighbours | 0 of 697 marks left |
| While it is being indexed | gone |
| 40 during an import | none came back; `chats.db` clean (`state.db`: see 1) |
| With a reader open | rows gone at once, bytes 1.1 s after the reader closes |
| `kill -9` during a delete, 12 times | the chat is whole or gone; the others unchanged |
| Deleted by `8f8d6ba2d` | gone, index included |
| Deleted by `d86be390` | bytes gone at the next start of the new version |

**Going back to `8f8d6ba2d` and `d86be390`, and forward again**, with chats added and
deleted between: nothing lost but the deleted chat; what was added is found within 10 s.
`d86be390` never saved OpenCode, Pi and Copilot chats, so what is said in them there
is not found later.

**Broken on purpose**

| Case | Result |
|---|---|
| `kill -9`, 8 times while indexing and 30 times during import and indexing | goes on, nothing lost, integrity ok |
| Disk full (2 MB left) | usable; 15.7 s after there is room all is saved |
| Missing table or trigger | rebuilt in 0.6-0.8 s, right results meanwhile |
| Damaged index or item pages | rebuilt in about 20 s, chats unchanged |
| Read-only | searches work and say when they are incomplete |
| Locked for 8 s while indexing | goes on by itself |
| Two engines on one folder | ok |

**Speed and size**

| | `8f8d6ba2d` | `fc653ee30` |
|---|---|---|
| First start, chats saved already, until all is indexed | - | 33.3 s |
| First start, 1.35 GB of transcripts to import | 52.5 s | 51.2 s, indexed too |
| CPU time for that import | 28 s | 42 s |
| Most memory during that import | 250 MB | 256 MB |
| `chats.db`, 1,460 MB | - | +132 MB (9%) |
| Search while 8 agents write, p50 / p95 | 1,033 / 2,185 ms | 35 / 116 ms |
| Most memory meanwhile | 820 MB | 119 MB |
| Cost per saved item, no searches | 4.24 ms CPU, 10.7 KB | 4.45 ms CPU, 11.0 KB |
| Sending in a chat of 60,000 items | 6-11 ms | 6-11 ms |
| Opening it | 8.0 ms | 7.9 ms |

- While it imports and indexes, p50 / p95: opening a chat 10.6 / 16.2 ms (once 421 ms;
  376 ms before search), sending 6.2 / 10.7 ms, searching 33 / 157 ms.
- Quiet: 25-42 ms p50 for most searches, 105 ms for three common words. The first after
  a restart: 80 ms, or 242-276 ms with nothing cached. The builder's 10 ms p50 / 41 ms
  p95 was not reproduced with these chats and words; the 0.28 s was.
- `workspacer search` through a real hub, process start included: 30-34 ms p50, 111 ms
  for three common words.

## Not tested

- macOS and Windows, slow or network disks, power loss (only `kill -9`).
- Real agent CLIs, and the signed-in `claude`.
- The native app, the TUI and /m-next at this commit: engine, hub and
  `workspacer search` only.
- Search over linked machines.
- A build with `rusqlite` 0.44 itself (see 1).
