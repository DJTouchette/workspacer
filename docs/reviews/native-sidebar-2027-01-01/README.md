# Click-through of the desktop sidebar ("layout A"), 2027-01-01

**Verdict.** The list itself works: each agent state gets the right mark, word and count, and pins, splits, Later and Done survive a restart. The problems are around it: linked machines, what opens at start, the right-click menu, and rows that move under the pointer. There are 30 bugs: 6 high, 17 medium and 7 low.

- **Tested:** `main` at `27cf9aa59` (a few days after 0.172.0), release build of `apps/native` and the Hub, on Linux/X11 in a virtual display with software drawing.
- **Agents:** a stand-in `claude` program. The signed-in CLI was never used.
- **Changed:** no app code. This folder holds the report, its pictures and the [test kit](kit/README.md).
- **Intended behaviour** comes from pull requests #159, #165 to #170, #199 and #201 to #204, and `docs/triage-view-and-lookout.md`, `docs/session-roster.md` and `docs/hub-federation.md`.

Four testers (subagents) each took one area. "Checked twice" means one of them found it and a second, separate run from a fresh home showed it again. Otherwise the number of times it was seen is given.
"New with layout A" is from `git blame`. Where nothing is said, I did not look it up.

## Bugs, ranked

### High

**1. Pin, Do later, Mark done and Bring back do nothing on a linked machine's chat.** Checked twice.
1. Link a machine that has a chat.
2. Right-click the chat and choose Pin. (Or Do later, Mark done, the row's tick, or Bring back on one in Done.)

- Happens: the menu closes, nothing changes and nothing is said. Writing to a linked chat in Done does not bring it back either.
- Expected: #204 says all of these work.
- Cause: `apps/native/src/controller.rs:64` refuses the change for any remote session, and the refusal is never shown. The same pin sent straight to the Hub works. The refusal dates from 2026-12-18, before #204.
- Picture: panel 2 is after clicking Pin; panel 3 is after the same pin sent to the Hub.

![Linked chats: before, after Pin, pinned through the Hub, machine off, Ctrl+J, app restarted](img/01-linked.png)

**2. A linked chat that finishes unopened never turns green.** Checked twice.
1. Start a chat on the linked machine and one here. Open neither.
2. Let both finish.

- Happens: the local row gets the green dot, "Finished", its reply and a count. The linked row only dims ("Remotedone" against "Localdone", panel 1 above).
- Expected: the same marks on every row. Waiting, working and failed do work on linked rows.
- Cause: the Hub stores the finish under the other machine's bare id (`services/hub-rs/src/services/sessions/session_open.rs:727`); the app looks it up as `hub:<machine>/<id>` (`apps/native/src/sessions/sets.rs:60`).

**3. Starting the app opens an arbitrary chat and clears its "Finished" mark.** Checked twice.
1. Let several chats finish without opening them, then open the newest.
2. Quit and start the app.

- Happens: the chat with the lowest internal id opens, not the one you had open. It counts as read, so you can miss a result. It can be far down the list, or one you put in Later. A split left open does come back correctly.
- Expected: the last open chat, or none. The docs say only a chat somebody opened loses its mark.
- Cause: `apps/native/src/sessions/session_controller.rs:893` takes the first key of a map sorted by id. Opening a project on the Projects page does something similar (`ui/shell/navigation.rs:731`). Older than layout A.
- Picture: "Chat 7" was open. After one start "Chat 6" is open and read; after archiving it and starting again, "Chat 2".

![Three starts, each opening another chat](img/02-start-opens-other-chat.png)

**4. "Stop current turn" does not stop a chat unless it is the open one.** Checked twice.
1. Open chat A. Chat B is working.
2. Right-click B, choose Stop current turn.

- Happens: A shows "Action unavailable for this session or connection; nothing was sent". B keeps working.
- Cause: `session_controller.rs:485` requires the chat to be the selected one; the menu offers the item on every working row. Older than layout A.

![The red notice appears in the open chat](img/03-stop-not-open-chat.png)

**5. The right-click menu is cut off in windows under about 760 px high.** Seen by two testers, every time.
1. Make the window 820x560 (the app allows 720x480).
2. Right-click a chat.

- Happens: the last items, including Mark done and Archive, are off screen and the wheel does not scroll. At 1280x720 a pinned chat loses Mark done and Archive. At the default 1120x780 an 18-item menu fits with about 20 px to spare; a chat pinned between two others has more items and by calculation does not fit.
- Cause: `ui/sessions/session_menu.rs:142` has no height limit or scrolling. Older than layout A.

![Menu running off the bottom](img/04-menu-cut-off.png)

**6. Rows move under the pointer, so Archive can hit the wrong chat, with no Undo.** Checked twice.
1. Rest the pointer on the archive icon of an idle chat.
2. A chat further down starts a turn and jumps to the top.
3. Click.

- Happens: everything moved down one row, so the chat above the one you aimed at is archived. Only a working chat gets the 6-second Undo (`ui/sessions/archive.rs:226`). You can get it back from Session history.
- The same shift happens when a new chat arrives while you are scrolled down.
- Expected: hold the order while the pointer is on the list, or offer Undo every time. Moving to the top on a new turn is as documented.
- Picture: the pointer was on "Charlie"; "Bravo" was archived.

![Before, after the move, after the click](img/05-archive-wrong-row.png)

### Medium

**7. With a count chip on, the chat you open leaves the list.** Checked twice. New with layout A.
1. Have 4 finished chats and click the green count.
2. Click the second row.

- Happens: the row disappears as it opens, nothing is highlighted, and the next row slides under the pointer. `j` then goes to the first row. A new chat started under a chip or a search is missing from the list too.
- Cause: `ui/shell/navigation.rs:425` keeps only matching rows, and `:483` gives way for a project filter only.

![Each opened chat vanishes: 4, 3, 2, 1](img/06-opened-chat-leaves-filter.png)

**8. A failed or interrupted chat shows a green dot in its split row.** Checked twice. Dates from #165.
1. Start a chat that fails, and open another chat.
2. Ctrl+click the failed one to put them side by side.

- Happens: the split row, and the split's icon in the collapsed sidebar, show green. The chat's own row and title show red.
- Cause: `ui/sessions/split_rows.rs:146` returns green for anything unseen before looking at the result.

!["Echo fails": green under Splits, red everywhere else](img/07-failed-shown-green.png)

**9. Juno's row shows green when her turn failed.** Seen in all five cases: failure, sign-in needed, usage limit, crash, cut off by a restart.
1. Start Juno, then open another chat.
2. Make her turn fail.

- Happens: a green dot and "Nothing needs you". Her chat's own title dot is red.
- Cause: `ui/sessions/lookout.rs:442` treats any unseen turn as a success.

![Panel 2: Juno is green although her turn failed](img/08-juno-and-linked.png)

**10. Some keys open a chat the list does not scroll to.** `G` checked twice; the others seen at least twice.
1. Have 40 or more chats. Press Esc, then `G`. (Or Alt+Up from the first row, or Ctrl+J to a chat further down.)

- Happens: the chat opens, but no highlighted row is in view.
- Cause: rows never drawn count as zero height (`ui/sessions/sidebar.rs:367`, `:384`); Ctrl+J never asks the list to scroll (`ui/shell/bus_commands.rs:564`).
- Picture: panel 1 is after `G`. Panels 2 and 3 show the one-row shift from bug 6.

![No highlighted row after G](img/09-selected-not-in-view.png)

**11. Restart the app while a linked machine is off and its chats vanish, pinned ones too.** Checked twice.
1. Link a machine with chats and turn it off. Its rows turn grey, "Unreachable".
2. Quit and start the app.

- Happens: only the "unreachable" chip is left, and choosing it says "No matching sessions". The rows return with the machine.
- Expected: `hub-federation.md`, Phase 4: shown as unreachable, not silently gone.
- Picture: the last panel under bug 1.

**12. "Continue" fails on a linked chat that was interrupted.** Seen 3 of 3.
1. While a linked agent is working, stop and start that machine's Hub.
2. Click Continue on its "Interrupted" row.

- Happens: raw text, `message delivery rejected: daemon returned 409 Conflict: {"error":"session has ended…`. Typing a message works, and so does Continue on a local chat. Cause not found.

![A linked and a local interrupted chat](img/10-linked-continue.png)

**13. Ctrl+J stops at chats on a machine that is off.** Checked twice.
1. Have a linked chat that waits for an answer. Turn its machine off.
2. Press Ctrl+J.

- Happens: the unreachable chat opens before local ones, although it cannot be answered and is no longer counted.
- Cause: `next_needing_you` (`ui/shell/bus_commands.rs:581`) does not check that the machine is reachable.

**14. A subagent keeps "working" after the Hub restarts.** Seen 3 of 3 with its parent chat open, never with another chat open.
1. Join the app to a separately running Hub and open a chat whose subagent is working.
2. Stop and start the Hub.

- Happens: the parent says "Interrupted", but the subagent still shows as working and cannot be cleared. Clicking it gives a 404. I did not try whether an app restart clears it.
- Cause: the open row's old subagents are kept (`session_controller.rs:772`).

![Panels 1 and 2: "Reader one" still working](img/11-ghost-subagent.png)

**15. After a restart every idle chat is bright, with a blue "Paused".** Checked twice. New with layout A.
1. Have several idle chats you have already read.
2. Quit and start the app.

- Happens: the dimming that means "nothing to do here" is gone, and "Paused" has the same blue as "Working".
- Cause: `ui/sessions/sidebar.rs:1756` dims only the muted colour, and Paused is not muted.

!["Idle and seen" before and after a restart](img/12-restart-paused.png)

**16. A search is easy to leave on by accident.** Seen twice.
1. Press `/`, type a word, press Enter, then Esc twice.
2. Collapse the sidebar.

- Happens: the search stays on, with no clear button. Collapsed, the sidebar shows 10 of 127 chats and no sign of a filter.

![Collapsed sidebar with a hidden search](img/13-rail-hides-search.png)

**17. Saved splits push the chats out of view.** Seen in two window sizes.
1. Save 6 or more splits and make the window 820x560.

- Happens: not one chat row is visible. The section takes up to 240 px and cannot be collapsed. The open split is not scrolled into view, and the collapsed sidebar shows only 4 with no hint of more.
- Cause: `ui/sessions/split_rows.rs:14`, `:16`.

![Splits fill the sidebar](img/14-splits-crowd-out.png)

**18. The "machine is overloaded" card leaves no room for the list.** Seen in every size tried.
1. Keep the computer busy for a minute in a small window.

- Happens: at 720x480 no chat row is left and the footer is cut off; at 820x560 less than one row; at 1280x820 about 4 to 5 instead of 7. "Not now" dismisses it.

![Less than one row left](img/15-overload-banner.png)

**19. A row's tooltip covers its own right-click menu.** Seen by all four testers and in my own run.
1. Move to a row, right-click within half a second and keep the pointer still.

- Happens: about three menu items are hidden until the pointer moves; sometimes longer.

![The tooltip over the menu, which is also cut off](img/20-tooltip-over-menu.png)

**20. Right-click menus do not work from the keyboard.** Seen once per key.
1. Open a row's menu. Press Down: nothing. Press Tab, then Enter.

- Happens: Enter pressed a button behind the menu and collapsed the sidebar. Ctrl+K does not offer Pin, Do later, Mark done, Bring back, Rename or Archive, so the first four need a mouse.

**21. Some text is too faint.** Calculated from the theme colours, not measured on screen; the usual minimum is 4.5.
1. Switch through the themes and look at the row times and at a selected failed chat.

- Row times are 2.3 to 3.7 in 7 of 8 themes. "Failed" on the selected row is 1.8 in Nord and 2.8 in Gruvbox. The model name is 2.8 in both light themes.

![All eight themes](img/16-themes.png)

**22. The collapsed sidebar hides Juno's own state.** Seen each time.
1. Collapse the sidebar while Juno works, has finished or has failed.

- Happens: no mark for any of the three; only her question shows. The doc says it shows the same marks. Cause: `ui/sessions/lookout.rs:542`.

**23. "Separate chats" has no Undo.** Seen 2 of 2.
1. Name a split. Right-click it and choose Separate chats.

- Happens: the split and its name are gone at once. #165 promised an undo. Cause: `ui/conversation/split.rs:539`.

### Low

**24. A second, dead "Juno" row appears after Close Juno.** Seen 3 of 3. Right-click her row, choose Close Juno: an ordinary "Juno · lookout" row shows up below. Writing in it gives a raw 410 error. It goes away later. [Picture](img/19-second-juno.png).

**25. The narrowest sidebar cuts off what matters.** Drag it to 200 px: "Needs your input" becomes "Needs your", and the count chips run off the edge. [Picture](img/17-narrowest.png).

**26. Two counts disagree with the list.** Pin 3 chats of which one has a child: PINNED says 4. With 14 open and 45 done chats, all read, SESSIONS says 59.

**27. Searching "lookout" shows Juno and "No matching sessions" together.**

**28. The Archive tooltip names a tab that does not exist.** It says "Session history → Archived"; the tab is called "Hidden".

**29. An open chat on a machine that is off still looks answerable.** The Send buttons stay, and a question card said "Answered" for an answer that was never sent.

**30. Smaller ones, seen once or twice each:**
- "Clear" does nothing on an ended child whose own agents still work.
- A normal quit moves the chats it cut off above newer ones and marks them "now".
- A subagent cut off by its parent's crash says "Completed".
- Starting a chat on a linked machine lands on the Hosts page with "Queued on box as q_…", although it started at once.
- A long machine name, or a long name for Juno, leaves the folder name blank.
- After a restart Juno is paused, but her row still says "Nothing needs you".
- Tab skips "Install Codex" and "Claude CLI", and never scrolls the list.
- Text size 20 enlarges the chat but not the rows.

## Compared with the old layout: missing or hard to reach

- **Waiting chats are no longer on top.** A question older than 14 finished chats sits below them, off screen, where the old Status view had it under "Needs you". The amber count finds it in one click. Ctrl+J, described as "Next session waiting on you", visits the finished ones first. This follows the design, but of all the taste matters I would look at it first. [Picture](img/18-waiting-below-finished.png): panel 1 is the list, panel 3 after clicking the amber count.
- **No total.** The number of chats shows only when nothing has a mark or a filter is on.
- **No grouping by project.** As designed. Instead: right-click, Show only this project; the Projects page; or search for the folder. One project at a time, and Juno and the other projects' counts disappear meanwhile.
- **Only in the right-click menu:** Pin, Unpin, Move up and down, Do later, Bring back, Open in its own window, Rename split, Separate chats, Copy session ID.
- **Easy to miss:** opening a chat beside the current one. Ctrl+click is named only in Settings, `Ctrl+\` only in Ctrl+K, and I found no mention of middle-click.

## Matters of taste

- At the default width a title keeps about 22 characters, and 8 or 9 at the narrowest. The time and two buttons that always show take the rest.
- Search matches title and folder path only. Parent folders count, so your user name matches every chat. Up and Down do nothing in the search box.
- In the collapsed sidebar and the count chips, only colour tells waiting, failed and finished apart. The collapsed sidebar has no counts.
- Working is blue in the list but purple in the collapsed sidebar.
- 36 subagents take 36 rows and cannot be folded.
- Mark done, and Archive on an idle chat, give no message. Two quick clicks on one spot marked two chats done.
- "Archive" in the sidebar is "Hide" and "Hidden" in Session history.
- Pinning a chat in Later or Done changes nothing you can see.
- A chat in its own window looks like one that is beside another, and its menu has no "bring back here".
- A Later chat cannot get a new time without Bring back first.
- Pin, Do later and Mark done on a child act on its whole family without saying so.
- Juno's row mixes two things: the left dot and text are about all your chats, the right dot is about her. "1 need you" should be "1 needs you".
- Nothing says that Juno started an agent.
- The "This machine" filter hides Juno, although she runs here.
- A linked chat's title does not name its machine.
- A chat whose agent crashed has no Continue button; an interrupted one does.

## Saved chat content (listed only, not looked into)

- **With more than 100 chats, a restart drops the older ones' last result.** With 122 chats, the 22 oldest came back without their last turn: the failed count went from 7 to 5, and finished ones lost their reply line. Seen on 2 starts of one saved home. Cause: a limit of 100 in `services/claudemon/src/daemon/mod.rs:33`.
- **Chats whose agent stopped, crashed or was cut off open empty,** and after Continue show only new messages. Juno's too.
- **Resumed linked chats show no history** after their Hub restarts, and the reply to a new message did not appear.

The last two may come from the stand-in, which writes no transcript files as the real CLI does. Check them with a real agent before acting on them.

## Checked and fine

- **States:** working, question, approval, plan, finished, idle, stopped, failed, sign-in needed, usage limit, crash, background work. Mark, word, second line and count agree, in the list and collapsed. Answering or allowing clears the mark.
- **Restart and lost Hub:** pins, Later, Done and the other chats' marks are kept after a quit or a kill. Losing the Hub shows "Offline" and recovers.
- **Order:** output and opening a chat do not move rows. Children and grandchildren nest under their parent.
- **Pins and splits:** pin order; every way to open a split; three chats in one; rename; restore after a restart; archive and Undo inside a split.
- **Own window:** open, raise, move into a split, bring back, close.
- **Actions:** rename (long, empty, same name), archive, Undo on a working chat, restore, delete with its question, Later returning on time, 45 chats in Done, the first tidy-up card and its Undo.
- **Size and looks:** 144 chats; dragging 200 to 512 px and resetting; zoom 70 to 200 %; Chinese, Arabic and emoji names; all 8 themes on the sidebar.
- **Linked machines:** mixed order, machine label, filter, answering and allowing from here, two machines at once. Going off shows within about 1 second (37 if it froze), coming back within about 3.
- **Juno:** off, starting, working, asking, renamed, started fresh; agents she started, with their marks and reports; "by Juno" with its reason.

## Not tested

- The real `claude` CLI (on purpose), Codex and other agents.
- macOS, Windows, Wayland or Hyprland, and how smooth scrolling is on a real graphics card.
- Two real computers over a network, or more than two linked machines. "Linked" here means several Hubs on one computer.
- Linked chats side by side or in their own window; subagents, terminals and browsers on linked machines; "Continue on this computer".
- Notifications, the site-permission state, "No activity for N min", and a subagent that asks for approval.
- More than 30 child sessions (the 36 were subagents), hand-made project groups, and search, chip and project filter all at once.
- Custom themes, contrast measured on screen, and the light theme beyond a look at the sidebar.
- Closing the main window with its button (quitting was done with a signal), Show folder, Resume…, the splits menu in the collapsed sidebar, typing emoji into Rename, and deleting for good a chat that is in a split.
- Juno's timed wake-ups and idle reset; the phone and web pages; the terminal client.
