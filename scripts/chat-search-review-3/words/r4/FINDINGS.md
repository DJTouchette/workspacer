# Words, last look: 5be604353

`./run.sh <script>`, output in `log/`. Claude and Antigravity are stand-ins; the other CLIs are real. Hub and engine are debug builds.

## The four
| | Now | Runs |
|---|---|---|
| W1, `<command-line>…` lost from a Claude chat | **fixed**: in the chat and found, in a terminal, by stream, and read from the transcript again (`reread.py`). `typed.py`: all 7 providers, only a lone `<skill>…</skill>` is not found (known) | 3 of 3 |
| W2, closing line in the middle | **fixed**: 2,688 fleet messages and 1,204 link updates with hostile content, none the user's (`attack.py`). Real parent and child (`quoting.py`) | 2 of 2 |
| W3, chats moved by 46100a6b3 | **fixed** (`moved_old.py`) | 2 of 2 |
| W4, whose the first message is | **fixed**: Juno's task, on a linked machine seen from both sides, in a fork, after a resume and a kill; a person's first message after the task was taken back is theirs (`tasks.py`, `tasks4.py`) | 2 of 2 (19 checks each), and 1 of 1 |

## A. Search misses or shows something wrong without saying so
None in ordinary use.

## B. Data at risk
**The start of a deleted task stays in a file of the hub.** New: 419839098 leaves nothing (run).
- Steps: an agent starts a child with `zqsecret task`. Fork the child, take the task back in the fork (`sessions.revert`), go on there. Delete the child and the parent from History.
- Got: `data/agent-launches.json` still has `"agentTask":"zqsecret task SAY a"`, also after a restart, as long as the fork is there. No chat shows it any more. 2 of 2 (`left.py`; a third run ended early, as the child did not start in time).
- Should: nothing of a deleted chat is left. Up to 200 characters.
- Cause (traced): the fork copies `agentTask` from its source's record (`hub-rs/src/services/launch/agent_spawn.rs:1461`), and a revert does not take it off.
  A hash of `beginning` in place of the words would do.
- Otherwise clean: deleting the child, its fork and the parent leaves no trace in the hub's or engine's files, at once or after a restart (`tasks4.py`, 1 of 1).

## C. For later
- **Old Codex rollouts without events** (`chatcmp.py`, hand-written rows): `<skill>` whose text itself has `</skill>`, `<subagent_notification>` whose JSON has its closing tag, and an unclosed `<turn_aborted>` now show in the
  chat as the user's message and are found as theirs. 46100a6b3 and 419839098 left them out. With events, as today's Codex writes, nothing changes.
- **Claude rows that show as the user's message, and are found so, where 46100a6b3 knew them** (`chatcmp.py`): a command's output or a reminder that has its own closing tag inside; `<command-args>` with `</command-args>` inside;
  a command row with a tag that is not on the list (`<command-source>`), or with `<command-args>` or `<skill-format>` first. All hand-written; I know of no Claude that writes the last three.
  419839098 already had the first three.
- **`<task-notification>…</task-notification>` with a line under it** (`Read the output file to retrieve the result: …`) is found as the user's. The chat showed it before too. I believe some Claude versions write this, but did not check.
- **The same words as the task**, typed by the person after taking it back, count as the agent's.
- Own words after a pasted old move message (without its last line) are not found (read: `after_generated`).

## Held up
- **Claude's real forms** read by 46100a6b3, 419839098 and this version from one transcript: name before message and the other way round, arguments with markup and several lines, `/compact`, `/clear`, skills, output, errors, caveat with command,
  bash input and output, reminders, interruption: the same chat and the same matches in all three.
- **`agentTask` against the first message:** 20 of 20 for Codex, Claude, Copilot and ACP with short tasks, over 200 words, over 200 characters, CRLF and blank lines, and a result schema; 4 of 4 for Claude and Codex in a terminal.
- **A person's first message stays theirs:** in a fork, a fork of a fork, a resume, a hand-over with and without the take-over text, a child without a task, and after a revert.
- **Hub's messages sent for real to all 7 providers** (`hubsends.py`): kept as sent, none found as the user's: live, killed, indexed, and from Claude's and Codex's own files again. Hand-over, brief request and move (`hubtext.py`, `moved.py`) too.
- **FORMAT to 4:** 250 chats indexed by 46100a6b3 are indexed anew: 0 silent misses, 16 of 16 queries as with a fresh index (`upgrade.py`, 1 of 1).

## Not tested
Real Claude and Codex transcripts of older versions, Juno on a linked machine with an older version, real forges.
