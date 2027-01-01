# Round 3, opening a match in the clients (area `apps`)

Builds: **r3** = 419839098, **r4** = 5be604353 (hub, engine, terminal app; the desktop app is r3's, it did not change), **head** = 46100a6b3 (round 2).
Real hub, `wks-tui` in tmux, `wks-native` under Xvfb (read by OCR; where OCR said wrong I looked at the picture, and count by the picture), `/m-next` in Chromium. Claude and Antigravity are stand-ins, the others real CLIs with a fake model. Load was 10 to 40.
`bash run.sh <build> <log> <seconds> <script> args` runs one; logs are in `log/`.

**No must-fix. Everything of my area that was said to be fixed is fixed.**

## 1. Fixed or not

| Finding | Now | Build | How | Runs |
|---|---|---|---|---|
| S3 (my N1) terminal: busy agent pushes the opened message off | **fixed** | r3, r4 | `tui_running_codex_fast.py` (real Codex, instant tools) | r3 18 of 18, r4 6 of 6 |
| | | r3 | `tui_running.py` (stand-in that writes in bursts) | 14 of 14 |
| S4 (my N2) subagent's chat, same words: terminal | **fixed** | r3, r4 | `sub_same.py`: 3 s apart, 3 in one second, all in one millisecond, no times, next to each other, 2,600 long | r3 141 of 141, r4 15 of 15 |
| S4: desktop | **fixed**, as far as the app holds the chat (last 2,000 rows). Further back it says "That message was not found here. This is the newest match." | r3, r4 | the same, `sub_far.py`. On head every one of them opened the last | r3 22 of 22, r4 11 of 11, of those where the palette opened (C1) |
| `/m-next`'s deleted chat (my N3) | **fixed** | r3, r4 | `next_deleted.py`: in the list or not, opened before or not, clicked 0 to 2 s after, open while it is deleted, left and back, after a reload. Says it was deleted, the message box is off | r3 14 of 14, r4 12 of 12 |
| A task an agent gave is not "You" | **right** | r3, r4 | `opening.py`: Codex, Copilot, ACP started with `spawn_agent` | see 2 |
| M1/M2 of round 1, terminal | hold | r3, r4 | `tui_hops.py`, 3,400 and 6,000 messages | r3 48 of 48 openings and 12 of 12 repeated words, r4 24 of 24 and 6 of 6 |
| M3 of round 1, desktop | holds | r3 | `native_hops.py`, 3,400 and 6,000 | 42 of 42 |
| Desktop: resume from a match with its own provider | holds | r3 | `native_resume.py` Codex, Antigravity, ACP, Claude; listed or only in History | 8 of 8 (ACP once too slow under load, right alone) |

## 2. Who said it

| | the task (agent's) | the user's next message in that chat | a chat the user opened |
|---|---|---|---|
| hub, live and after a restart | assistant 3 of 3 | user 3 of 3 | user |
| CLI | assistant | user | user |
| `/m-next` list | Agent | - | You |
| desktop list | Agent | - | You |
| terminal list | shows no speaker | | |

The same on r3 and r4. A match opens at the task in all three apps. The opened chat itself heads the task with "you" (terminal), as it does without search.

## 3. New findings

### A. Search misses or shows something wrong without saying so
None that is new and likely.
- **A1, minor. `/m-next` finds a subagent's message by its time only.** If all messages of the chat have the same millisecond, it opens at the end ("Opened at that turn. The words are in work that is folded …", 6 of 6 wrong); if they have no time, it takes an earlier one with the same words, silently (4 of 6 wrong). With three in one second it is right (3 of 3). I know no agent that writes such files. `js/views/match.js:56`; the answer names the item now, but the page does not use it. head: the same (run).

### B. Data at risk
None.

### C. Everything else
- **C1, minor. Desktop: after Escape in a subagent's chat, Ctrl+K can do nothing, and what is typed next counts as shortcuts.** Seen only while the machine was busy.
  - Steps: open a match in a subagent's chat, Escape (closes the find bar), Ctrl+K, type.
  - Happened: no palette. An `n` in the words opened "New session" and the rest was typed there. A second Ctrl+K opens it.
  - Runs: at least 8 times in the scripts above, always after a subagent's chat; at load 42 `ctrlk.py` 2 of 2; at load 20 0 of 12. In a session's own chat 0 of 12.
  - Cause (read, not traced): the find bar gives the keyboard to the message box (`close_find` -> `focus_editor`, `apps/native/src/ui/shell/navigation.rs:755`), and a subagent's chat draws none.
  - head: yes (seen once in `far.head`; 0 of 12 in `ctrlk.py` at low load).
- **C2, minor. Desktop: in a long subagent's chat, the first "previous match" goes to the end of the chat.** Match 100 back open, Enter in the find bar for the one 1,300 back: the bar says "1 of 2", the view shows the last messages. The second time it is right. `sub_far.py`: first time 1 of 1 wrong, and in `sub_same.py` 2 of 2; second time right. In a session's own chat 5 of 5 right (`own_far.py`). head: the same (run). Cause not looked for.
- **C3, minor. Terminal: who scrolls down to the end is not taken along by new messages** until the chat is opened again. 4 of 4; head: the same (run). The desktop app does follow.
- **C4, minor. A match that a revert took back, opened from an old result list,** shows another place of the chat without a word (terminal 2 of 2). The desktop's find bar says "No matches". Search itself no longer lists it (2 of 2).
- **Once, not explained:** one `sessions.search` ended with "call timed out; outcome is unknown" (r3, load about 30, builds running, 1 s after five subagents' files had appeared). Not again in about 23,000 searches, among them 35 fresh starts of the same kind (`searchhang.py`, `searchhang2.py`, `searchfirst.py`, `searchflap.py`). It is an error, not a silent miss.

Looked wrong, but is not:
- A new subagent's chat can be found, be missing for some seconds, and be found again. Each answer that lacked it said `incomplete: chats 2`. In 22,760 searches after all was found, none lacked it.
- Up to 5 s after such files appear nothing is said (the written limit). 21 of 21.
- Two identical user messages in the same millisecond are one in the desktop's chat; the chat shows it so without search.

## 4. What held up

- Terminal, by hand, in a Codex chat that works fast (`tui_hands.py`, r3 three times, r4 once): scrolling up at once or after 2.5 s is not pulled back (16 of 16); older messages load at the top (4 of 4); resize to 90x30 and back (8 of 8; head lost it when busy); a second match while the first still loads (12 of 12; head 0 of 3); leave and come back follows (4 of 4); a later part reverted, the open match stays (4 of 4).
- Desktop (`native_hands.py`, r3): wheel up stays (2 of 2), wheel to the end follows (1), second match while the first loads (3 of 3), Esc and another (1), later part reverted (1). `native_running.py`: 7 of 7 in working chats.
- Desktop, main's new sidebar (`native_hidden.py`, r3): a match in a chat that is in Done, in Later, archived, closed, or listed opens right (6 of 6), and all but the archived one are listed then.
- `/m-next` (`next_odd.py`, r3): 21 of 21, among them 14 hops, working chat, new messages.
- Terminal: deleted chats 4 of 4, linked machine 3 of 3 and its deleted chat.
- Find bar next/previous in subagents' chats of up to 900: right each time it was tried (8).

## 5. Not tested

- Real Claude and Antigravity; the subagents' files were written by hand in Claude's form.
- The desktop app built from 5be604353 (no difference in its code).
- A task given by Juno or from a linked machine, and sessions that agents started before this version: the hub has no note of who gave the task then (read).
- OpenCode and Pi in the apps.
