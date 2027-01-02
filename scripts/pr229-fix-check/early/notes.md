# Ends of a Claude terminal's turn that no hook tells of, its input line, and messages on their way (local/early, e1 to e8)

Real Claude Code 2.1.358 through the rig, a local fake model (`model.py`). `run.sh <build> next|all` runs a pass.

| Script | What |
|---|---|
| `ends.py` | an end is seen: /compact failed or canceled, interrupts, the engine away |
| `works.py` | a turn is not ended while Claude works; every state of `sessions/<pid>.json` |
| `drafts.py` | the input line around an interrupt (needs pyte: venv) |
| `queued.py`, `merged.py`, `onebyone.py` | messages taken as one prompt; kills at the records |
| `longsend.py`, `changed.py` | long texts, and texts that Claude changes |
| `own.py`, `mistaken.py` | other prompts beside ours: nothing is counted as arrived that is not |
| `takenover.py`, `behind.py`, `record.py` | a message that goes out behind other text |
| `quickness.py`, `many`: `durable.py` (not run yet) | how long a send takes; 200, then a kill, all providers |

Known, no finding by itself:
- `works.py` "the row works all the time": stopblockslow, stopslow, queued, queuedhere, fgagents. From Claude's own `Stop`; main the same.
- `drafts.py` "went out alone" for bs, up*, and what stands behind a person's text; "draft still somewhere" for draft-arrow, burst*, backslash (cut in two, no letter lost) and person-compact (cleared on purpose).
- `changed.py`: bang, image, no-command*, cost, slash, stdout, reminder-only, notification. Main the same.
- `mistaken.py same`: a person's own "ok" and ours cannot be told apart; and a person's prompt that Claude lost counts there as a failure.
- `own.py refuse*`: a message that the user's hook refused and another prompt behind it is told to nobody. `own.py agentstop engine`: the row sticks. Main the same or worse.
- `own.py resume` "chat 2": the same conversation in two sessions.

## e9 (4b8f5af55), e10 (2257dab48 = e9 and the newest main)
`run.sh e9 next`: 155 of 181 held. On e10 a smoke list (17) and `files.py` (six kinds of ending, 28 turns) held. New scripts: `within.py`, `files.py`, `split.py`, `splitdies.py`.
- record, behind, takenover (the messages behind a draft, that e8 doubled): all held. The record goes about 0.5 s after Claude wrote the prompt; kills inside that time (`within.py one`) held.
- The failures are those listed above, and two that main has too, each a message lost and told to nobody, only if Claude dies within tenths of a second:
  - `mistaken.py okend both 12 4`: our "ok" typed between a person's Enter on "is that ok" and the begin of that prompt. e8 told it, e9 and main do not.
  - `splitdies.py <2|3> 10 slow`: Claude takes waiting messages as more than one prompt and dies when it wrote the first. e10 10 of 10, m2 12 of 12 (of 20 deaths each). Same as `queued.py equal|signs|links agentwrote` when they fail.
- `split.py` (nothing killed, no strace): Claude splits as often on m2 (23 of 140) as on e10 (19 of 140).
- `files.py` expects one file item for each call, so Write and Edit of one file are two. A file that only a command wrote has none if the engine is killed as the turn ends (not run on main).
- `strace` on the shim makes the splits frequent (`slow`); without it a run with no split shows nothing.
