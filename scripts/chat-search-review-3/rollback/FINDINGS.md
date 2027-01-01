# Rollback, round 3 (419839098 = r3)

Old versions: main 0efb48d3d, pr3 4ef3b2c11, head 46100a6b3 (the script's word "head" in phase names means the newer one, here r3). Release engines alone, and the real `workspacer serve` (debug). Logs in `log/`. Claude, Antigravity are stand-ins; the engine scripts use the repo's stand-in agents, `serve.py` the real Codex, Copilot, OpenCode, Pi, ACP.

**No must-fix. No chat lost, no deleted chat shown or found on r3. One small hole in the fix of S6.**

## 1. Round 2's findings of this area

| Round 2 | Now | How | Runs |
|---|---|---|---|
| S6: deleted text that an older version left stays in `state.db` | fixed for an update and for a rollback after which the file grew; one rare hole (N1) | `gaps.py`: pr3 deletes 40 of 200 chats while it imports | pr3 left text in 4 of 6, after r3 0 of 6 (round 2: 2 of 7 kept it) |
| | | `gaps.py` main, streamed chats | 0 of 3 before and after |
| | | `rebuild.py`: 57 MB `state.db` with 106-125 deleted prompts in it; clean 1 s after the start | 5 of 5 |
| S2 (/clear on main; fixed elsewhere, only noted) | open, a bit better | `clear.py main` | 8 of 10 chats lack a part (was 10 of 10), search silent; whole: terminals that r3 had cleared before. Resumed: still a part missing |
| | | `ghost.py` | main->r3: no second session now, 0 of 2; r3->main->r3: still a second session, messages found twice, 2 of 2 |

## 2. New

### Must-fix, should-fix
None.

### Minor

**N1. r3 does not always notice that an older version wrote to `state.db`, so text deleted there can stay.**
- Steps: r3, stop, main, delete some sessions, stop, r3. (`hole.py`, `header.py`)
- Happened: the version in the file's header still said 3.55 after main in 255 of 263 short uses, so no `rebuild_due` and no rewrite. SQLite writes that number only together with page 1, and a delete that frees no page does not touch it.
- How often it matters: rarely. The real main left text in 0 of those 263. SQLite 3.46 alone, with the engine's statements, left text in 7 of 2,400 small uses, 3 of them with the header at 3.55. One of those given to r3, started twice: the first prompt was still in `state.db` (1 of 1). One with the header at 3.46: cleaned (1 of 1).
- Should: be cleaned as well. Not by the header: for instance r3 notes size and time of `state.db` when it stops, and takes another one for an older engine's.
- Cause, traced with the files: `is_of_older_sqlite`, `store/compact.rs:87`. A first update from main is not affected, its header says 3.46. Before: 46100a6b3 never cleaned (run in round 2).

**N2. A file left out after two crashes does not get its "once more" at a resume after an older engine looked at it.**
- 46100a6b3 and pr3 count such a row (`reading`) up at every look and write a smaller `far`: (2, MAX) became (3, 0), then r3 made it (5, MAX) (`reading.py`, 1 run). A resume on r3 tries again only below 3 (`session/conversation/import.rs:404`, `store/chats.rs:819`; read, not run).
- It is never silent: the chat and the import say why, and `import-chats` reads it, 1 of 1. Nobody is stuck: all engines refuse it alike, main does not know the table and shows the chat from its file (73 items).

## 3. Held up

- **Random rounds with the oracle** (`rounds.py`): 70 in 14 folders: r3->main->r3 32, main->r3->main->r3 (plain update first) 15, main and 46100a6b3 in turn 8, 46100a6b3 10, pr3 5. All seven providers, rewinds, deletes, stops and kill -9 with replies under way. On r3 every chat whole, in order, nothing twice; no deleted or taken back text found or in the bytes of `chats.db`, no deleted text in `state.db`; both files sound. All words found within 5 s of the start; index whole after 10-21 s (that is the 10 s quiet time). (Without `/clear` on main: S2.)
- **Special states**, 200 chats: killed while indexing (131-182 to go), importing (107-158 of 200 in), making a damaged index anew (`search_rebuild` there, old tables there, damage not yet noticed): main 2 each, pr3 and 46100a6b3 1 each, all right. All found 3-14 s after r3's start, each miss before that with `incomplete`. 0 chats changed by content hash.
- **Kill -9 in a delete:** 16 on r3 then main, 16 on main then r3: whole or gone everywhere, bytes too.
- **`rebuild_due`:** r3 killed 0-0.6 s after its start, the table there, main opens the file without a warning, lists History, saves a new chat; r3 then finishes: table gone, text gone, rows and main's chat there (5 of 5; the kill came before the rewrite was done each time).
- **`earlier_transcripts` with all transcripts:** `/clear` on r3, then 46100a6b3 or pr3 with more `/clear`s, then r3: 11 of 11 chats whole and in order on both, nothing read twice. main leaves the column alone.
- **Index format 3 and 2:** each engine makes the other's chats anew, the whole index stood 10-14 s after the start with 290 chats; meanwhile chats are read, no silent miss, no doubled hit, no old words.
- **Real `workspacer serve` with main** (`serve.py`): clean stop: 0 faults, all nine kinds of agent, hub files (jobs, links, config, tokens, sidebar, kept, push, memory, analytics) alike on main and back. Kill -9 of both: the same twice, but OpenCode did not start within its time on main, and the chat said so ("did not answer in time"); the machine was at load 20. Alone with less load: 0 faults (OpenCode, Copilot, Pi). The "analytics" line in the kill logs is from messages sent between the two looks.

On main only, as before (main's own, not r3's): a Codex chat that went back shows the old messages, a deleted Codex session is still answered from Codex's file.

## 4. Not tested

- Real `claude` and `agy`, macOS, Windows, power loss.
- `state.db` over 100 MB in use: by the docs it is not cleaned until it is smaller.
- A kill exactly within the `VACUUM` of `state.db` was not seen for certain. Linked machines that answer. The older apps (20 of 20 in round 2, not repeated).
