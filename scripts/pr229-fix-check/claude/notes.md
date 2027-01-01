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
