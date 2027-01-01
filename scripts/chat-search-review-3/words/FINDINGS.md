# Words, round 3: 419839098

Scripts here, `./run.sh <script> [args]`, output in `log/`. Real hub and engine (debug build). Claude and Antigravity are stand-ins, the other CLIs are real.
`attack.py` runs the kernel's rule and the hub's own builders of fleet and link messages (compiled from w/r3) on thousands of texts.
"head" = 46100a6b3.

## 1. Said to be fixed

| | Now | How checked | Runs |
|---|---|---|---|
| M1, a typed message hidden by its start | **fixed for what round 2 had; one form is worse (W1)** | `typed.py`: round 2's 15 forms and 8 more (own words before, after and on the line of a generated text, CRLF, BOM, fenced, steered) | 7 of 7 providers, live, killed, indexed |
| S1, hand-over texts as the user's | **fixed for new chats**, not for moves made before (W3) | `hubtext.py`, `moved.py` | switch 1 of 1, brief 1 of 1, move 2 of 2 |
| An agent's task as the user's words | **partly** (W4) | `tasks.py` | a child of an agent here: 4 of 4; Juno's, and on a linked machine: 0 of 2 |
| Index format 2 to 3 | **fixed** | `upgrade.py`, 400 and 1,200 chats indexed by head | 2 of 2: 56 searches meanwhile, 0 silent misses, the oracle found no problem, 16 of 16 queries as with a fresh index |

## 2. New findings

### Must fix
**W1. A Claude message that is only XML named `<command-…>` or `<local-command-…>` vanishes from the chat, and from search.** See MUSTFIX.md.
Rare, but the person's own message is gone from the chat, which head and main do not do.

### Should fix

**W2. An update or report with one of the closing lines in its middle is found whole as the user's words.**
- a) Link updates: a review comment or ticket text with a line that ends in `>>>`, as `Promise<Map<string, Array<number>>>` or a Python prompt. 172 of 172 kinds of update
  (`attack.py`, the hub's own builder; no real forge). `>>>` is only meant for a message of a linked machine's assistant.
- b) Fleet messages: a worker whose last message has a line that ends like one of the 12 ends. Real parent and child: search `"worker finished"` gives
  `[fleet] Worker finished: …` with `kind: user`, 2 of 2 (`quoting.py`). Needs an agent that quotes such a line.
- Should: not the user's words.
- Cause (traced): `LINK_ENDS` is one list for all link texts, and `after_generated` (`user_request.rs:165`) takes the first line that ends so. A comment's lines
  are all quoted (`  > `) by `link_updates::quote`: such lines can be passed over. `>>>` belongs to the peer message alone. For fleet messages the last end that leaves only
  generated text behind it would do.
- Before: head hid these; main finds them.

**W3. Chats moved to another machine before this version still have the whole brief as the user's words.**
- Steps: `sessions.move` with both machines on head, update both, search `"its notes"`. Got `kind: user`, 1 of 1 (`moved_old.py`); by the rule 2 of 2 briefs.
- Cause (traced): `QUOTING` (`user_request.rs:99`) wants the new last line `(End of its notes.)`, which older messages lack. Main writes the same old text.
- The old text can be told by its fixed first paragraph and `Its notes:`. It is cheapest now, with `FORMAT` going up anyway.

**W4. A person's first message is shown as the agent's after the task was taken back; and most tasks are still the user's.**
- a) A child of an agent: take back its task (`sessions.revert`), type `minekoala instead`, search `minekoala`: `kind: assistant`. 2 of 2, also indexed.
  It is found, but under the wrong name. `is_first` (`store/chats/index.rs:742`) asks only whether nothing was asked before; the hub then goes by `taskedBy` alone (`sessions/live_controls.rs:537`).
- b) The task is still `user` where Juno gives it, where an agent or Juno gives it to a linked machine (seen there and from here), and in a person's fork of the child: 2 of 2 each.
  `taskedBy` is set from `parentSessionId` only (`launch/spawn_plan.rs:620`), which the hub takes off for Juno and does not send to a linked machine; a fork does not copy it. Main and head have b) too.

### Minor
- **A message that is only one element of the other listed names is not found**, though the chat shows it: `<skill>Write a skill that checks …</skill>`. 7 of 7 providers. People do write
  prompts as XML; `<skill>` is the likely one.
- **A pasted generated text with own words in its middle** is not found: between the lines of a whole report, or anywhere in a compaction summary or move message. So is
  `This session is being continued from a previous conversation: why …? See ~/…/y.jsonl`, all typed. Only by the rule (`attack.py`).
- **A generated text pasted whole, and nothing else**, is not found. I think that is right: nothing in it is theirs, and Find in the chat has it.
- **Compaction summaries** that end with the summary, or with `… without asking the user any further questions.`, count as the user's. Whether a Claude version ends them so was not checked.

## 3. What held up

- **Hub's texts:** 2,016 fleet messages (every kind, every sort of entry, answers of many lines, CRLF, Japanese, 100 KB, tags, `>>>` inside) and 516 link updates: none is the user's.
  Every version of both templates in git (119 combinations) too; that history begins 2026-12-29.
- **Sent for real to all 7 providers** (`hubsends.py`): report, supervisor, pull request, peer, agent, interruption, and a take-over as first message. Every provider keeps them as sent, and none is found as the
  user's: live, killed, indexed, and read again from Claude's and Codex's own file.
- **Own words around a generated text:** 427 of 441 forms are the user's; the other 14 are the "between" cases above. After the hub's blocks 8 of 8.
- **With a picture** (`picture.py`): found as the user's with Claude, Codex, Copilot and Pi.
- **A person's first message stays theirs** in an ordinary chat, a resume, their fork, a chat handed to another provider, and a child started without a task.
- **Find in a chat equals search** (`findeq.py`): 800 queries on 8 chats each, ASCII with control characters, quotes with spaces and digits, and other letters: 0 differences, also none from the second opinion.
  40,000 random cases of `all_in_text` against search: 0.
- **Oracle and paging:** `text2.py`, two full rounds (932 messages, 824 queries: not indexed, indexed, changed, indexed again): 0 problems. Paging 586 chats at 100, 30 and 7 a page, still and
  while agents write (`search_paging.py`): nothing missing or twice.

## 4. Not tested
- Real pull requests, tickets and schedules (their texts only, through the builders); a real Claude; older Electron wording (not in this git history).
