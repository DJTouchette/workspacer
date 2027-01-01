# Opening a match in the clients (area `apps`), 46100a6b3

Real hub, `wks-tui` in tmux, `wks-native` under Xvfb (read by OCR, odd results looked at by eye), `/m-next` in Chromium. Claude is the stand-in, its long chats are rows added to its transcript; Codex, Copilot and ACP (OpenCode) are the real CLIs with a fake model.
The machine was very busy (load 20 to 30).

## 1. Round 1 findings

| Finding | Now | How checked | Runs |
|---|---|---|---|
| M1 terminal: second match opens at the end | **fixed** | `tui_hops.py`: chats of 3,400, 6,000 and 20,000 messages plus one of 1,500; random order, with and without Esc, back to the first. Round 1's `search_ui_tui5.py`, `6.py` | 56 of 56, and 7 of 7 |
| M2 terminal: opens at a later message with the same words | **fixed in chats of sessions, not in a subagent's chat (N2)** | `tui_hops.py` (words repeated near and far, neighbours too), `linked_same.py` (chat on another machine), `search_ui_tui4.py`, `5.py`, `6.py` | 18 of 18; 3 of 3; 7 of 7 |
| M3 desktop: shows, then jumps away | **fixed** | `native_hops.py`: chats of 3,400, 6,000 and 12,000, and one of 2,600. On fc653ee30 the same script jumps to 2,000 back | 56 of 56 within reach (10,000) |
| `/m-next` reach | fixed as a text | still 1,500 turns; the doc says so now (`remote-mobile.md:566`), and the page says so for a match further back | 7 of 7 |
| Deleted chat from an old list: terminal | **fixed** | `tui_deleted.py`, `tui_odd.py`: never read, read before, left open, after a hub restart, on a linked machine. Says "This session was deleted from History", and its row goes | 9 of 9 |
| The same: desktop | **fixed** | `native_odd.py`: "This session was deleted", and a message is not sent | 7 of 7, one on a linked machine |
| The same: `/m-next` | **partly (N3)** | `next_deleted.py`: right when only History knew the session; not when the page still lists it | 2 of 2; 0 of 8 |
| `search -n 2` does not say there is more | **fixed** | `cli.py`: says so when cut, and not when all were shown | 9 of 9 |
| One character: no reason given (S4) | **fixed** | `a`, `#`, `é`, `#1`, `a a`, `"` in the CLI, terminal, `/m-next`; `#1` in the desktop app. An only `猫` or emoji is searched. See N4 | 1 run each, `/m-next` 2 |
| Desktop: chat opened from a match resumed with its own provider (new fix) | **works** | `native_resume.py`: message sent after the match was opened. On fc653ee30 the same Codex and Antigravity chats were resumed as Claude and failed | Codex, Antigravity, ACP, Claude: 4 of 4 in the list, 4 of 4 only in History; same session each time; Codex and ACP knew the earlier words |

Part of round 1's M3 was the script's: "a match 1,500 back does not open" looks for `number1500x`, and that message says `walrusfifteenhx`. There was no such match.

## 2. New findings

### Must fix
None.

### Should fix

**N1. Terminal: in a long chat whose agent is busy, the opened message is pushed off the screen within a second.**
- Steps: a chat of more than 400 items, whose agent works fast. `<leader>/`, an old message, Enter.
- Got: the message is at the top, and 0.3 to 0.5 s later the view is 2 to 4 messages further on, and stays there, without a notice. `tell30z` -> `tell33z`; `alfa2901q` -> `alfa2897q`.
- Expected: it stays.
- Runs: real Codex, tools that take no time: 3 of 6 wrong (`tui_running_codex_fast.py`). Codex with one tool a second: 0 of 6 wrong. Claude stand-in, which writes its items in a burst: 9 of 13 wrong (`tui_running.py`, 2 runs; one more opening in run a looked for a word that is not in the chat). Nothing running: 0 of 4 wrong there, 0 of 56 in `tui_hops.py`.
- Cause (read, not traced; the shift fits the number of items that arrived): just after opening, the hub's `ready` asks for one more read (`apps/tui/src/app/session.rs:61`). It has the same limit, so its window starts as many items later as were added. The scroll is a line counted from the top, and is corrected only for a wider read (`app/mod.rs:778`).
- fc653ee30: yes (run, 6 of 7 wrong).

**N2. Terminal and desktop: in a subagent's chat, a match still opens at the last message with the same words (M2).**
- Steps: a subagent's chat of 900 messages says "please rerun the otter suite" 50, 450 and 451 from the end. Search `rerun otter`, open the second or the third.
- Got: the one 50 from the end, in both. The desktop's find bar says "3 of 3". No notice.
- Expected: the one chosen. `/m-next` does it right (3 of 3).
- Runs: `sub_long.py`; terminal 4 of 4 wrong, desktop 4 of 4 wrong (2 runs each).
- Cause, terminal (read): the answer for a subagent's chat has no `item_ids` (`services/claudemon/src/daemon/api/conversation.rs:858`), so `place_in` (`apps/tui/src/types.rs:1192`) finds no place, and the words decide.
- Cause, desktop (read): `is_hit` (`apps/native/src/conversation/find.rs:56`) takes the same time **or** the same snippet, and the last one that fits is taken (`ui/conversation/find.rs:547`). The time alone would tell them apart.
- fc653ee30: yes (run: 2 of 2 wrong in each).

### Minor

**N3. `/m-next`: a deleted chat that the page still lists looks empty, and is offered for resuming.**
- Steps: stop a session, open `/m-next`, search. Delete the session from another client. Click the old match.
- Got: "No messages yet … Send a message to resume it: same conversation". Sending says "This session was deleted from History and cannot be resumed", so nothing is lost. 0 of 8 right. The row stays in the page's list, also after a reload; its chat is right after the reload.
- Cause (read): `findPast` returns when `sessions` has the id (`js/store.js:1317`), and nothing reads the `deleted` that the chat's read now carries (`conversation.rs:720`).
- fc653ee30: yes (round 1).

**N4. Desktop: the reason for too short a search shows only when the palette is empty.** `a` and `a a` list actions, and say nothing about chats. `palette.rs:1548` (`items.is_empty()`). It may be meant so. 2 of 2.

**N5. Desktop: a stopped Copilot chat cannot be resumed.** It says "Ended. This provider can't be resumed from here", so it is no wrong resume. Before that, a sent message shows a raw "daemon returned 410 Gone: wrapper disconnected" or "409 Conflict: {…}". The terminal client resumes the same chat with `S`. `Provider::resumable`, `crates/workspacer-kernel/src/provider.rs:65`; main has the same (read).

## 3. What held up

- Far back: 20,000 messages in the terminal. In the desktop app up to 10,000; further back it says "This message is too far back to show here" (2 of 2).
- Repeated words in a session's chat, also four in a row: desktop 32 of 32, and 3 of 3 on a linked machine, `/m-next` 9 of 9, terminal above.
- The very first message of a chat: terminal 2, desktop 2, `/m-next` 1, all right.
- A match opened while the agent works: desktop 7 of 7 (`native_running.py`, short Codex chat and long Claude one, still right after the turn), `/m-next` 6 of 6.
- New messages arrive below an open match: the view stays; `/m-next` 2 of 2, desktop 2 of 2.
- A subagent's chat, words said once, up to 900 back: 5 of 5 in each client.
- `/m-next`, hops over two chats: 28 of 28. Six providers live, killed and stopped (`search_ui_providers.py`): no failure.
- Terminal: chats of five providers that only History knew, opened from a match and resumed with `S`: 5 of 5, same session and provider.

## 4. Not tested

- OpenCode: it did not start in this rig. ACP gave no answer to one message under load; not followed up.
- `猫` typed into the desktop app (the test's keyboard could not).
- An older linked machine.
- Real Claude and real Antigravity. Real Claude's subagent files: mine were written by hand in the same form.
- A long chat that is reverted or forked while a match is open.
