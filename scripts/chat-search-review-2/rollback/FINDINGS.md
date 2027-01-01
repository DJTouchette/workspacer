# Going back to an older version and forward again (round 2, 46100a6b3)

Old versions: pr3 = 4ef3b2c11, main = 0efb48d3d, fc = fc653ee30. Release engines alone, and the real `workspacer serve` of each (debug).
"Forward" = head started again on what the old one left. Logs of all runs are in `logs/`. Scripts: first line says how to run.

No must-fix. No chat lost, no deleted chat shown or found on head, in all runs. Two things to fix, one of them (S1) only after main.

## 1. Round 1

| Round 1 | Now | How | Runs |
|---|---|---|---|
| Going back holds (`faults.py back`) | still holds, pr3 and main | same script: the 5 chats made on head, 5 made on the old one and 5 gone on with there are found at once, whole index 10 s later; only the deleted chat is gone | 1 of 1 each |
| Deleted by the old version is gone, index too (`deletes.py old`) | still holds, pr3 and main | same script: no bytes, no rows | 1 of 1 each |
| 1. Text of a deleted chat stays in the files | partly: what the OLD engine (SQLite 3.46) leaves in `state.db` head does not take out (S2) | `gaps.py` | 2 of 7 on pr3 during an import; 0 of 5 in `chats.db` with streamed chats |
| d86be390 never saved OpenCode, Pi, Copilot | main (0efb48d3d) saves them, so it is no loss here | `rounds.py`, `serve.py` | all found |

## 2. New

### Must-fix
None.

### Should-fix

**S1. A Claude chat that was `/clear`ed on main lacks a part on head, and nothing says so.** Nothing is destroyed: the words are in Claude's own transcript.
- Steps: head: a Claude session, two messages. Stop. main: one message, `/clear`, one message. Stop. Start head. (`clear.py main`) Also without head before: main, `/clear`, update.
- Happened, clean stop: 10 of 10 chats with a `/clear` on main lack messages and replies. Terminal: what was said on main before the `/clear` is missing. Headless: what was said after it is missing, and if head had cleared the chat before, all that was said on main. With kill -9 of both: 5 of 5 terminal chats, 0 of 5 headless ones (those agents ran on; likely their journal had it).
  Real output: `claude-pty 704774a9 chat: lost ['u:lmtsuuof', 'a:lmtsuuof', 'b:lmtsuuof']` and `search was SILENT (no incomplete) about: [('zuljbarnjb', ...)]`, still so after the import of all.
- Then, when the terminal chat is resumed on head, Claude goes on in the transcript from BEFORE the `/clear`, and the missing messages are added at the end, behind later ones: order `mcquadqr svzaxlyk zfhbaxut(after /clear) lmtsuuof(before it)`. Seen in 2 of 5 chats; the other 3 still lacked some.
- Also: a Claude terminal that runs on from main to head after a `/clear` there is in History a second time, under the transcript's id. Each message is found twice, in both sessions. `ghost.py main,head` 3 of 3, `head,main,head` 5 of 5 (0 of 1 when head had not cleared it too).
- Should: be in the chat in order, or the chat and search say that a part is only in Claude's files.
- Cause. Traced by the rows and files: main writes the new transcript (or none) over `sessions.transcript_path` and does not know `earlier_transcripts`. In 2 of the 5 cases head has the file's name and still does not read it:
  (a) the file is in `earlier_transcripts` and grew on main, but `behind_from` only reads files after the one the chat's place is in (`session/conversation/tail.rs:530`, used in `daemon/chat_import.rs:297`);
  (b) terminal: the row names another transcript than `<session id>.jsonl`, which is beside it and not read to its end; `files_of` (`daemon/chat_import.rs:170`) looks at it only if the row's file is gone, and `claude_transcripts` (`daemon/spawn.rs:944`) gives up when `earlier_transcripts` is empty. Read, not traced: reading `<session id>.jsonl` and every earlier file that grew would mend all terminal cases but a second `/clear` on main. For a headless chat cleared on main nothing names the file.
- The docs name this limit ("Which transcripts a Claude session went through is known only for a `/clear` that an engine with `earlier_transcripts` heard"), but not the wrong order, the second session, or that search is silent.
- Others: main shows no more than this itself after its own restart, and makes the second session too (run, main->main 1 of 1). pr3: does not have it (run, 10 of 10 whole). fc: no loss (run; one message there was refused with 503, which is no loss).

**S2. Words of chats deleted on the older version can stay in `state.db` for good.**
- Steps: `gaps.py pr3 5 importing 10`: pr3 imports 200 chats, 40 are deleted meanwhile, stop. Start head, wait 20 s, stop, start, stop. Look for the deleted first prompts in the files.
- Happened: left by pr3 in 3 of 7 runs; in 2 of 7 still there after head ran twice (`example in state.db, page 47: ...needle125 Keep the tool names and chan...`). No row has it, no search or page shows it.
- Should: be gone. New deletes on head are clean, but everybody who updates brings a file written by 3.46 along, with what it left.
- Cause: known from round 1 (3.46 keeps old bytes in a rebuilt page); head never rewrites the file for it: `rebuild_mostly_free` (`store/compact.rs:285`) only runs when most of the file is free. Read: bytes 96-99 of the file name the SQLite that wrote it last, so one `VACUUM` at the first start after an older one is possible. `state.db` is small. fc and main leave such text too (round 1; read).

### Minor

- **On main only, not head:** `/sessions/:id/conversation` of a deleted Codex session still answers with Codex's own file, a Codex chat that went back on head shows the taken-back messages and not the new ones, and after a `/clear` only one part shows. It does so for its own sessions too. All right again on head.
- **Damaged index, then the older engine deletes a chat:** the reply is 200 with `chat_left: database disk image is malformed`. The next start of head takes the chat out. With half of the index pages damaged 15 of 24 deletes answered so; 24 of 24 were gone.
- **Damage in index pages that nobody reads is not noticed** and stays until a search or a write needs them (1 run). No search was wrong by it.

## 3. What held

- **Random rounds** (`rounds.py`): 123 rounds head -> old -> head over 24 folders (pr3 58, main 53, main and pr3 after each other 12), and fc 8. New chats, messages, resumes, rewinds (19), deletes, stops and kill -9 with replies under way, agents that ran on, Claude and Codex each headless and in a terminal, OpenCode, Pi in both modes, Copilot, Antigravity, ACP. After every return each chat was whole, in order, nothing twice; all words found within 3 s (once 8.7 s) of the start; the index whole after 10-21 s; no miss without `incomplete`; nothing deleted or taken back found or in the bytes; both files sound. (Most main folders ran without `/clear`: S1. One message sent in the moment of a kill reached nobody, as documented.)
- **Chats made on main, by provider, all found on head:** Copilot, OpenCode, Pi, Antigravity, ACP (main saves them itself), Claude and Codex (main leaves their saved chats alone and writes none; head reads the files), and the chats of Codex's subagents. Not found: only S1. Copilot and OpenCode subagents have no chat of their own on either version.
- **200 chats, 60 MB, from special states** (`states.py`), 4 runs each on pr3 and on main, 0 chats lost or changed by content hash:
  | State head was killed in | Result |
  |---|---|
  | indexing, 102-273 chats to go, 3-8 MB of `-wal` | 3.46 recovers the `-wal`; 6 deletes there; all found 4-13 s after head's start, misses said so |
  | importing, 16-187 of 200 in | the same; deleted ones, in or not yet in, did not come back |
  | making a damaged index anew: begun, half way, `search_rebuild` there; 3 pages or half of all | old engine starts, deletes and saves; head ends the work in 8-15 s, no old table left |
  | a delete, 0.5-30 ms in: 32 on head then old, 32 on old then head, for each of pr3 and main | the chat was whole everywhere or gone everywhere, bytes included: 128 of 128 |
- **Rows rewritten by SQLite 3.46.0 itself** on files of 3.55 (delete an item, rewrite, cut, grow a reply; 40 chats a run): the triggers work, all new words found at once, no old one. 12 of 12 runs.
- **Real serve** (`serve.py`): pr3 and main, stop and kill -9, 4 runs, real Codex, Copilot, OpenCode, Pi, ACP; 9 agents ran on both ways. Jobs, links, sidebar, renamed session, config, tokens, memory, push, History and `headless-analytics.sqlite` (27 rows) are the same on the older hub and back on head. Two lines in the logs say FAIL and are none: under heavy load OpenCode gave no answer in 150 s once (the run after was right), and with kill -9 the token counts differ by the messages I sent between the two looks.
- **Older apps:** fc's terminal and desktop app, on the hubs of pr3, main and fc, after head's apps had run: 20 of 20 checks.
- main leaves the columns `subagents` and `earlier_transcripts` as they are.

## 4. Not tested

- The real `claude` (stand-in: `/clear`, rewinds and hooks as the project's own tests have them) and real `agy`.
- pr3's and main's own terminal and desktop apps (not built), macOS, Windows, power loss.
- Linked machines that answer: the link was to a closed port, only its file was compared.
- A release from before chats were saved. A full disk while going back. Questions and decisions put on the old version.
- More than 300 sessions gone on with on main.
