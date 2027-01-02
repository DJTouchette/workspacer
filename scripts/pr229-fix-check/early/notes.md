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
