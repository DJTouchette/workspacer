# Chat search review: speed, size, deleting, going back a version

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
