# Claude's input line (its "composer"): what keys do, and what an interrupt leaves in it

npm Claude Code 2.1.358 in a terminal of its own, no engine, a local fake model. `venv/bin/python3` needs `pyte`.
`keys.py`: each key, 6 fillings, at the prompt and in a turn (one run each). `back.py`: 25 cases of an interrupt. `clear.py`, `count.py`, `recipe.py`: clearing.

| Key | At the prompt | In a working turn | Danger |
|---|---|---|---|
| Ctrl+U | clears one shown line up to the cursor; once more takes the line break | the same, stops nothing | none seen; text behind the cursor stays; Ctrl+Y brings back what it took |
| Ctrl+C | clears all | **interrupts** | twice at once **ends Claude** |
| Esc twice | clears all | interrupts | when empty it opens "Rewind" |
| Ctrl+S | puts all aside ("draft stashed"); it is back after the next message | the same | takes the place of a draft put aside before, which is gone |
| Ctrl+K, Ctrl+L, Esc once | do not clear it | Esc interrupts | |

One write of 64 or more Ctrl+U does nothing; 44 once failed too, with the message right behind it.
`recipe.py`: 3 writes of 20 Ctrl+U, 20 ms apart, then 50 ms, then the message: 36 of 36, at 50 and 120 columns, from 1 to 200 lines; a working turn went on.

After an interrupt the input line holds:
- interrupted before the first word, line empty: the message sent, cursor at its end. 8 lines or more, and 950 characters or more, show as `[Pasted text #2 +7 lines]`; the number is a new one.
- interrupted before the first word, a draft in it: only the draft. The message is not put back. The two are never mixed.
- interrupted in a tool or in the text: nothing, or the draft.
- `/compact` canceled, line empty: `/compact ` with its words, and nothing in the transcript. With a draft in it: only the draft, and the transcript gets `/compact` and `<local-command-stdout>Compaction canceled.` (stdout, not stderr).
It is there 0.1 s after Esc, when `sessions/<pid>.json` says idle.

Versions (`version.py`, npm packages, made-up key): `sessions/<pid>.json` has `statusUpdatedAt` from 2.1.172 (10 June 2026). 2.1.170 writes `status` and `updatedAt`, but no `statusUpdatedAt`. Both put the prompt back after Esc.

If the cursor was moved by arrows, Ctrl+U leaves what is behind it. Best way: 3 x 20 Ctrl+U, then 3 x 20 Ctrl+K, 20 ms apart. `both.py uk`: 22 of 22, and 22 of 22 with a background shell at work (cursor at the end, left, up, home; two lines, a pasted block, wrapped lines; nothing in it).
Not Down: 22 of 22 without a shell, but with a background shell at work Down leaves the input line for "↓ to manage", and the messages behind it never arrive (17 of 17 tries until the time ran out). Ctrl+E alone is not enough with the cursor lines up.

Ctrl+U and the next message in one read: the Ctrl+U do nothing (`cursor.py stalled`, 3 of 3). So wait until Claude has drawn (`redraw.py`, 6 of 6 with stalls up to 3 s).

`children.py`: in a terminal the status is busy while a background subagent works, shell while only a background shell does. Headless: idle with a shell, busy with a subagent. One run each.

**Best way found (`wait_first.py`), replaces the ones above:** one write of Ctrl+E and 20 Ctrl+U; wait until Claude has drawn (watch from before that write); 2 x 20 Ctrl+U and 3 x 20 Ctrl+K, each 30 ms behind the one before; 120 ms; then the message. 48 of 48, 0.27 to 0.32 s beyond the time Claude stood still (0, 0.5 and 3 s), cursor at the end, left, up, home. Without the Ctrl+E also 48 of 48, but it can wait for the whole limit: Ctrl+U at the start of the text draws nothing.
More than about 60 keys read at once do nothing (60 Ctrl+U with 60 Ctrl+K, 120 Ctrl+U). Through the engine, 60 line breaks were seen in such a case.
