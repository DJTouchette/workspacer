# The check of the Claude fixes (M3, M4, M5, R1, R2, R3, R5, R6, R9)

One command, for a build in `/home/user/rev/bin`:

    COV_BIN=/home/user/rev/bin/p2 /home/user/workspacer/scripts/pr229-fix-check/claude/all.sh [rounds, 3] [walks, 60] [jobs, 3]

It prints last what is left to look at (`FAIL` lines that are not in `known.txt`).

- `repro.txt`: the third review's own scripts, run through `on.py` (which gives the ida scripts the build of `COV_BIN` and judges what some only print), and `r3_resume.py`.
- `more.txt`: the other transport or old version, `kill` for `stop`, and each finding as steps of the walk.
- `walk2.py <seed> [steps] [stream|pty|mixed] [none|c27|d86]`: the random walk. `--steps '...'` replays. `shrink.py <log>` makes a failure smaller. `walks.sh` runs many.

## On bin/new (d2050ec75) and af91f7157 (p2)

| | bin/new fails with | p2 |
|---|---|---|
| M3 | `first_clear pty`, `typed_resume first`; steps-m3-* | holds |
| M4 | `ida_back` 4 of 4 kinds; "is whole" in `ida_versions`; steps-m4-* | holds |
| M5 | `ida_kids pty` and `stream`; steps-m5-* | holds |
| R1 | `ida_leftout` claude, grown, codex; with `pty` it held on bin/new too | holds after the resume; `grown`: opening it still does not say what is missing |
| R2 | `typed_resume back`; steps-r2 | holds |
| R3 | `upgrade pty`, `r3_resume pty`; steps-r3 | the second session is gone; the resume still goes on before the first /clear |
| R5 | `killclear ... dead`; steps-r5 | holds |
| R6 | `after_clear pty busy`; steps-r6 | holds |
| R9 | `branch.py` | holds |

## What a FAIL can also be

- `upgrade.py`, `/clear before` and `both`: what was said around a /clear made on the old version is on no record (known limit). In the app its `memory at` lines are its own: it does not wait for a /clear on c27.
- `ida_versions`, `remembers`: its model does not know that the agent goes on where the old version wrote last. `on.py` prints these as `note`.
- `after_clear`, "told that it was refused": 409 about 0.05 s behind a /clear at rest. Told, not dropped. Same on bin/new.
- `killclear pty`, "resumed in the last conversation" with an empty last file: /clear, then engine and agent killed at once. bin/new and bin/old too.
- `branch.py`: the cost falls at a /branch, as at a /clear in a terminal (the report's minor note).

## The walk's tags and what it allows

`[M4]`, `[R3]` and so on say what a failure looks like from what the session went through; `NEW?` is none of them, `SCRIPT` the script's own end.
Allowed: a message right before a kill that never reached the model; words around a /clear made on the old version in a terminal; the old version's mix-ups of terminals in one folder (`..` lines); after the loss of chats.db, a conversation gone back to stands last.

- N1: a terminal that is interrupted stays `responding`, and what is sent then waits (`stuck.py tool|text`).
- N3: the same if the engine is away when a turn ends (`stuck.py down`). The walk stops and resumes such a session.
- N2: a session nothing was said in cannot be resumed: Claude has no file of it.
- N4: refused, and told: a fork at a message of a fork nothing was said in yet; a fork of a fork at a message from before the `/clear` of its source (404). bin/old too (the second).
- w225 kind: a /clear made on the old version in the app, then a resume on the new one: it goes on before that /clear (known limit); the walk allows it.

## Walks run

- bin/new, seeds 400-423: 12 of 24 fail, all with M3, M4, M5, R5 or R6.
- p2, seeds 100-129, 200-239, 300-347, 500-523: 128 of 142 held. Two fail with E1 (w342, w518). The other 12 were the script's own, or the limits above; replayed with the corrected script they hold. The seeds give other steps since the script was changed: replay with `--steps`.
- E1, new in p2 (`error_kill.py stream`): the error of a failed turn is lost for good if engine and agent are killed while the message is saved and the error is not. bin/new holds.

## p4 (7a6f29bd3) and later

`walk3.py` is the walk with a stricter model (what `walks.sh` and the `steps-` lines of `more.txt` run now; `WALKER=walk2.py` for the older builds): results behind their calls, errors in a row, calls cut by a dead agent, rewinds to any message and with a kill in between, imports in the order in which things were said. It expects what was decided for the commit after p4: a message stays as long as one file of the session has it on its present branch. So p4 fails with `[B1]` where a copied message is taken back in a branch.

| | script | bin/p4 | bin/p3 |
|---|---|---|---|
| B2: an import is out of order if the session ends in a /branch nothing was said in | `clear_branch.py` | fails | holds |
| the same, and words taken back on an older version stay | `old_rewind.py c27` | fails | fails |
| E2: the second error of one turn is lost if the engine restarts between them | `error_twice.py` | fails | fails, bin/new too |
| a late result: one order live, another from an import (terminal) | `text_behind.py pty` | fails | holds |
| B1: /branch, /rewind there, /resume back | `branch_rewind.py` | fails | fails, bin/new too |
| what hangs on items that move | `moved.py stream\|pty` | holds | not run |

`amend_fuzz.py <seed> [trees]`: made-up transcripts, read in pieces and at once. `--no late,twice,errs,silent` leaves out what is known above.

Seen on c27 and d86, not for a later version to mend: with two terminals in one folder, a /clear in one can give its new file to the other, and two that were both cleared there cannot be told apart. The walk puts such sessions aside (`..` lines).

## Scope since 2027-01-01, after p4

Only (1) regressions against c27 and (2) history lost or given to the wrong session count. So `walk3.py` allows again that what was said around a /clear on an older version is missing (saved words have to stay), and an import into an empty chats.db may have the conversations in another order (`..` line, later). `known.txt` has what is left for later; nothing of groups 1 and 2 is in it.

- Group 1 and 2: `error_twice.py`, `branch_rewind.py`, `two_terminals.py c27|d86 first` (a coin toss: run it a few times). Group 1, order only: `text_behind.py pty`.
- Walks on p4, seeds 2000-2061 and 2100-2133: 86 of 96 held. B1: 2047, 2056, 2128. B2: 2032, 2104, 2116. Two terminals mixed up under c27 or d86: 2005, 2023, 2053. The script's own: 2013.

## p5 (10068077d)

- 3 rounds: what was left is `upgrade.py pty` (session dd; `cleared_close.py` is the short form) and `error_twice.py once branch`. `many_rewinds.py`: right, but slow.
- Walks, seeds 3000-3079 and 3100-3139: 113 of 120 held. The other 7 were the script's own (w3004, w3035, w3109, w3129, w3134), a told refusal (w3020, `fork_gone.py`) and a fork of a conversation that an older version had not got to run (w3033); replayed with the corrected script they hold.

## p7 (9928bfad6), without what needs an older engine

- Nothing of groups 1 and 2. Walks with "none", seeds 4000-4079: 80 of 80 held. `error_twice.py` in six forms: 24 of 24. `errors_row.py` (new: two or three errors in one turn, equal or not, with kills, /branch, /compact, /clear, resumes): all held once its model was right.
- `many_rewinds.py`: right, and as quick as p3.
- `amend_fuzz.py`, seeds 800-839, 900-929 and 1000-1029, `--no twice`: 98 of 100 held. 806 and 903: results that stand in a /branch stay although that branch was rewound (later).
- Later, c27 too: a /compact that fails with an API error leaves a terminal at "responding", and messages wait.
- 3 rounds of `repro.txt` and `more.txt` without the lines that need an older engine: 109 of 117 without a FAIL, the other 8 are known lines.

## p9 (05f6bf0), without mixed_up.rs

- Nothing that is worse than main. Walks 5000-5079 with c27 or d86: 78 of 80 held; 5100-5119 with none: 20 of 20; 5200-5239 in terminals and mixed: 38 of 40. 5008, 5225: the words went to the extra session the old version had made, which shows them. 5032: a message behind a /clear that never reached the agent, on c27 too. 5215: a turn behind a /clear in the app on d86 is in no chat, on c27 too.
- `walk3.py` now looks at the end for every word in some chat of the list, also of sessions put aside (NOWHERE, TWICE).
- `app_cleared.py`: cleared on an older version, in the app and in terminals. `clear_after_update.py`: /clear again in such a terminal. Both fail or show less on c27 too: compare, do not count.
