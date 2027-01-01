# Search for every provider, phase and delete (round 2, 46100a6b3)

Real `workspacer serve` (debug build; release engine where said). Codex (both modes), Copilot, OpenCode, Pi (both modes) and OpenCode over
ACP are the real CLIs against the fake model. Claude and Antigravity are stand-ins; mine (`bin/claude`) also does subagents, a permission
request and a slow /compact. `fc` = fc653ee30. Each marker found was also checked for session, provider, title, item and doubles.
Logs are in `log/`. Run a script with `./run.sh <log name> <script> [args]` (`BINV=fc` for round 1's build).

## 1. Round 1

| Finding | Now | How | Runs |
|---|---|---|---|
| S2: words of a subagent of a running Claude session are missing up to 5 s, silently | **Fixed.** Found 0 to 0.05 s after the row is in the file | `prov_late.py stream`, `pty`, a search every 0.1 s | 30 of 30 |
| S2, same for a Codex subagent (real CLI) | **Good.** 0.03 to 0.06 s | `prov_late_codex.py` | 5 of 5 |
| S2, a stopped chat that goes on outside | **As before, and now in the docs.** Missing 0.9 to 4.4 s, up to 34 answers in a row without a word | same scripts | 15 of 15 |
| Minor: a Claude chat used in a second terminal while ours runs | **Partly.** Ours in a terminal: found after 0.3 s (5 of 5). Ours as a stream: neither in the chat nor found, silently, until ours ends (5 of 5) | same | 10 |
| Held up: all providers through running, killed in an answer, restarted, stopped, resumed | **Still good** | `search_life_phases.py` | 2 runs each of 10 modes |

Round 1's search_life_cut, outside, edge, pty, bulk, sub and rewind were run on head too: no defect. Changed for the stand-in: its
outside turns, subagents and rewind. `search_access_late.py` needs the real Claude, so `prov_late.py` stands for it.

## 2. New

### Must fix

**P1. After /clear, what Claude's subagents said before it is not found, and the answer does not say so.**
- Steps: start Claude, let a subagent say something, type /clear, say one more thing, search for the subagent's words. Nobody searched between
  the subagent and the /clear. The same for a background subagent that says more after the /clear.
- Got (`prov_clearkid.py`): `running, after /clear  kitx NOT FOUND (silent), tailx NOT FOUND (silent), parentx found`. Still so after an import of
  all and after kill -9. Opening the subagent's chat gives 404 `subagent not found for that session`.
- Stream: found once the session has ended. Terminal: not even then; only after the next import of all (`stopped, later ... NOT FOUND`).
- Should: found, as the parent's own words from before the /clear are.
- Runs: stream 11 of 11 sessions; terminal 5 of 5 for the background one, 4 of 5 for the finished one (in the fifth a search came in between).
- Cause (read, and it fits: `chats.db` has no chat of them): `bring_up_children` (`daemon/chat_import.rs`) asks `children_of`
  (`providers/adapter.rs:263`), which looks beside the present transcript only, not beside `earlier_transcripts`. `import()` does look there.
  After a terminal ends its chat is up to the file, so `bring_up` returns before it comes to the subagents.
- fc: run. Terminal: the same, 2 of 2 sessions, and worse, as later imports did not help. Stream: the other way round. Those from before the /clear
  were found and opened (5 of 5), those after it never (2 of 2). So in a stream session this half is new.

### Should fix

**P2. A chat deleted at the moment it is resumed can come back for good (Codex).**
- Steps: resume a stopped Codex session and delete it from History 0 to 50 ms later.
- Got (`prov_delrace.py`): the delete says 200. The resume is refused (`execution lease changed during preflight`). No session is there, but
  the chat is: `found True, 2 items read, 1 chats in the file, in History False`. After a restart it is in History again.
- Should: gone.
- Runs: 4 of the 15 times that the delete won and the resume was refused (60 tries in three runs), and once in `prov_race.py`. Claude stream: 0 of 2.
  Rare in use: it takes two clicks or two devices within a blink. But it is a deleted chat that shows.
- Cause (read, not traced): `handle_spawn_managed` (`daemon/spawn.rs`, `used_again` then `bring_up_whole`) lifts the delete and reads the
  provider's file before `registry.start` can refuse. On a refusal only a fork is undone.
- fc: run, the same, 5 of 11.

**P3. What a subagent said in a turn that was taken back is still found.**
- Steps: a turn with a subagent. Take it back (Codex: revert; Claude terminal: rewind and a new message). Search the subagent's words.
- Got (`prov_backkid.py`): `'kitgone': '2 (sub) opens 200', 'peargone': '0'`. So also after a kill, a stop, an import and without `chats.db`.
- Should: not found, as the rest of that turn is not. Or the docs should say so.
- Runs: Codex 2 of 2, Claude terminal (stand-in) 2 of 2. fc: run with Codex, the same.
- Cause (read): a subagent's chat goes only with its whole session. Nothing ties it to the turn that started it.

### Minor

- **P4. Many searches at once make later ones say `importing` for some seconds, with nothing to import.** 20 running sessions with 40 subagents each,
  40 searches at once (release engine): 39 said it, and so did each search in the next 9 s. 2 of 2. fc: 0 of 40, and none after. Cause (read):
  each search starts its own look at all running sessions (`is_ready_to_search`, `tokio::spawn`), they wait in line for one lock, and go on when their
  search gave up. One look for all who wait would do. One search at a time was fine: 0.05 to 0.36 s, never `importing`. In the storms (section 3)
  every search said it.
- **P5. A subagent's file that is a FIFO** ends all looking until a restart: every later search takes 0.5 s and says `importing`, also once the file is
  normal again, and the chat of that stopped session does not open (timed out at 15 s). Other chats are still searched. 3 of 3, fc the same (run).
  Opening it blocks while the lock is held. Nobody has such a file by accident. A main transcript that is a FIFO does no harm.
- **P6. A conversation left by /clear that goes on in a terminal outside** is not found, also after an import of all (stream and terminal, 1 run each).

## 3. What held up

- **Deletes** (`prov_delete.py`; every provider, Claude, Codex in both modes, OpenCode, ACP, Pi headless): at rest, just after an answer was cut off, and
  while searches and imports ran. 27 chats, with Claude's subagents. Not found, not readable, not in History: at once, after imports, after the
  provider's own file grew, after kill -9 and restart. No text left in `chats.db` or its log. A running session is refused (409).
- **/clear** (`prov_clear.py`, both modes): five in one session. The user's and agent's words from before each are found, once: running, killed, restarted,
  stopped, resumed, without `chats.db`, with an earlier file deleted. Nothing after a delete.
- **Storms** (`prov_storm.py`): 20 to 24 running sessions, three searching threads, imports, stops, resumes, deletes. 4 runs, 1,367 turns, 356
  searches, 25 deletes. Every chat compared with what was asked and answered, at rest and after kill -9: nothing lost, doubled or out of order.
- **Same moment** (`prov_race.py`): stop, resume, search, import, read and delete of one session at once. 68 rounds over Claude and Codex (both modes) and
  Antigravity. No hang, no lost message; P2 is the one defect.
  (A terminal Claude session deleted and resumed in one moment shows its old words again: a resume reads the transcript, as the docs say.)
- **Odd transcripts** (`prov_odd.py`; main and subagent; running stream, terminal, stopped): unreadable (without root's rights), deleted, a directory, empty,
  cut in half, another conversation's, 300 MB. Old words stay, other chats are found, and all is well once the file is back. The 300 MB one says `importing`.
- **Odd modes** (`prov_modes.py`): starting, waiting for a permission, compacting, each also killed.
- **Streaming:** each word is found while the answer goes on (Claude, Codex, Copilot, Pi, ACP). After kill -9 in an answer the rest is found, all providers.
- **Forks, reverts, compaction, first import of 600 chats with four kills, Codex `exec resume` and Claude outside** with the engine up and down: good.
- **Archived** sessions of all seven providers are found, running and stopped, and gone once deleted (Claude, Codex).
- **A Claude conversation never in Workspacer** is not found until it is continued here, then all of it, and gone when deleted.

## 4. Not tested, and doubts

- Real Claude and real Antigravity. That a real Claude leaves its subagents' files with the old conversation on /clear is how the engine and its docs
  read it; I did not see it.
- Antigravity's subagents. Renamed titles (my rename call was wrong). Codex conversations adopted from outside (`codex exec` ones are refused).
- Linked machines and the apps. Who reads Workspacer as another user.
- At load 39 one search got no answer in 60 s (`prov_clearkid.py`, first run). It did not happen again in four more runs nor in the storms. I think it was
  the load, but have no proof.
- One oracle miss in `log/ph-agy2.txt` is the script's: the answer grew between its two reads.
- Three other scripts lost the bus at that time; that was the rig (no reading for a minute), mended in `search_life_lib.py`.
