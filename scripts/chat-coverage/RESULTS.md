# Chat coverage: results

**PR 3 (Claude and Codex chats saved) was checked at `49af306f`: see [PR 3 checked](#pr-3-checked) at the end, with its ranked findings.** All before that is the earlier check of #225.

#225 at `d72a3dda`, against main before it at `697165c6`. #225 was merged on 2026-12-31 (18:41 UTC), and main (`7a3d614f`) is the same code as `d72a3dda`, so everything below holds for main today. The first full round ran on `9460d267`; most of what failed there was rerun on `d72a3dda`, and the Commit column says which one a result is from. PR 3 was not pushed.

How tested: the real `workspacer serve` with the real CLIs (Claude Code 2.1.358, Codex 0.180.0, Copilot 1.0.129, OpenCode 1.19.6, Pi 1.12.0, and OpenCode as the custom ACP agent) against a local fake model, in an empty home folder. No account was used. Antigravity is always a stand-in. The read matrix was repeated for the saved five with `services/claudemon/tests/support/agents.py` (Copilot, OpenCode, Pi) and `agy` (Antigravity, ACP), `WKS_CLAUDE_BIN=/nonexistent/claude` and `WORKSPACER_USAGE_POLL_ON_BOOT=0`.

`scripts/chat-coverage/` holds the scripts. `(run)` = the script was run on main at `697165c6`, `(read)` = only seen in the code or the diff.

## Defects

### A. Would be saved for good, unless fixed before or in PR 3

**K1. An answer cut by an engine restart keeps only its end** (Claude, Codex)
- What: While the agent runs on, the chat has only the words after the restart, or nothing if the answer had already arrived. get_conversation, logs --last, send --wait and notify_when give the cut, an empty or the previous answer. Whole again after a stop or a second restart, because the provider's file is read then.
- Steps: `agents_midreply.py claude | codex: a 12 s answer, kill -9 after 6 s, start`
- Where: claudemon/src/providers/claude_stream/driver.rs:1204, 1254-1340; providers/codex/reattach.rs (replay_conversation)
- Before #225: fails (run)
- PR 3: Changes. Saved as the live log is, the cut answer stays.
- PR 3 checked: Fixed for the usual case (18 of 18 checks). Still cut in two for good when the turn had a call only the rollout has: P2.

**K2. A Codex chat forked or continued from the terminal loses its old part** (Codex)
- What: After an engine restart the chat, search and handoff hold only what was said since the fork. The agent still remembers.
- Steps: `handoff_cut.py codex; handoff_outside.py codex`
- Where: claudemon/src/providers/codex_rollout.rs: follows no forked_from_id
- Before #225: fails (run)
- PR 3: Changes. The import must follow the pointer.
- PR 3 checked: Fixed.

**K3. Codex "Undo from here" comes back after a restart** (Codex)
- What: The undone turns are back and everything said later is gone from chat, search and handoff.
- Steps: `handoff_cut.py codex: 4 turns, sessions.revert of the last, one more message, kill -9, start`
- Where: claudemon/src/providers/codex_rollout.rs:572 takes only names ending -<thread>.jsonl; Codex 0.180 goes on in ...-<thread>_<turn>.jsonl
- Before #225: fails (run)
- PR 3: Changes. The import must know these names.
- PR 3 checked: Fixed in the saved chat. An open /m-next page keeps the undone turn: P1.

**K4. A Codex subagent's words are put in the parent's chat** (Codex)
- What: The live chat of the parent holds the child's text and tool results as the parent's own. Gone after a restart, as the rollout lacks them.
- Steps: `agents_subagents.py codex`
- Where: claudemon/src/providers/codex/tui.rs:157, 345: params.threadId is not compared
- Before #225: fails (run)
- PR 3: Matters: the live log would be saved with them.
- PR 3 checked: Fixed.

**K5. Tool calls of a custom (ACP) agent are saved without command or file** (ACP)
- What: Saved input is {} or only {cwd}. No command, path, edit, board summary or subagent anywhere. Already saved this way by #225.
- Steps: `matrix.py acp, then look at the tool_use items; web_read.py acp`
- Where: claudemon/src/providers/acp/protocol.rs:378-411: rawInput of the first tool_call only, not of tool_call_update
- Before #225: fails (run)
- PR 3: No change expected. Seen with OpenCode over ACP; others may send it at once.

**K6. A Codex chat reads differently live and from its file** (Codex)
- What: Tool names (shell / exec_command), raw "Chunk ID" output, failed commands not marked, reasoning and the compaction mark gone, <turn_aborted> shown as your message.
- Steps: `web_misc.py kinds codex; apps_tui_chat.py codex`
- Where: claudemon/src/providers/codex_rollout.rs:161-190
- Before #225: fails (read)
- PR 3: Changes. PR 3 has to choose one form.
- PR 3 checked: Fixed: the same live, killed, stopped and with the files gone.

**K7. A deleted Codex chat can still be read by its id** (Codex)
- What: Gone from History and search, but sessions.conversation, transcript and handoff still answer, also after a restart.
- Steps: `handoff_delete.py codex`
- Where: claudemon/src/daemon/api/conversation.rs:256 keeps codex-threads/<id>.json
- Before #225: fails (run)
- PR 3: Changes. The import must not bring deleted chats back.
- PR 3 checked: Fixed.

**K8. Codex in a terminal: what came before the engine joined is missing** (Codex, terminal mode)
- What: The first turn's tool calls, and a first answer that began by then, are not in the live chat. If the whole turn was over, the row stays on "responding". Later turns are fine, and a restart heals it, because the rollout is read then. 8 of 8 launches on a quiet machine, 1 of 8 on a busy one; the fake model answers at once, so with a real one it is mostly early tool calls.
- Steps: `codex_join.py; store.py terminal codex`
- Where: claudemon/src/providers/codex/tui.rs:264: the turns in the answer to thread/resume are ignored; codex/translate.rs:302: a finished agentMessage is skipped
- Before #225: fails (run, 3 of 3)
- PR 3: Matters: the live log would be saved with the gap.
- PR 3 checked: Fixed in the chat. The row can still stay on "responding": P10.

### B. New with #225

**N1. OpenCode at its busy first start keeps Workspacer from starting** (OpenCode)
- What: The engine waits 20 s for agents and serve allows 20 s in all: "backend readiness timed out". serve exits and ends every other agent too. OpenCode is at full CPU for about 85 s on first use of a fresh config folder. Once over, 3 of 3 kills recover in 0.2 s. Reachable only through the engine: the hub refuses to launch OpenCode.
- Steps: `store.py midturn opencode (8 of 8 at the second kill); apps_hung_agent.py`
- Where: claudemon/src/daemon/mod.rs:481, 672; hub-rs/src/cli/serve.rs:497
- Before #225: passes: up in 0.2 s, though the OpenCode session itself is lost
- PR 3: None

**N2. S (resume) in the terminal app empties a saved Pi or OpenCode chat** (Pi, OpenCode)
- What: The hub starts Claude under the same id and the chat reads empty, also after a restart and in search. chats.db still has the items.
- Steps: `apps_wrong_resume.py`
- Where: hub-rs/src/services/launch/spawn_plan.rs:263; claudemon/src/session/conversation/mod.rs:371; tui/src/app/input/dialogs.rs:559
- Before #225: not comparable: main keeps no stopped Pi or OpenCode chat
- PR 3: None
- PR 3 checked: Fixed.

**N3. Workspacer's own notices are taken for the agent's last words** (The saved five)
- What: "Copilot stopped before it got the last message." is given as the last answer to Juno, get_conversation lastMessage and handoff. A worker cut off by a token limit, a refusal or a request limit is reported to its manager as "Structured result MISSING", though it wrote one.
- Steps: `juno_notices.py copilot | pi; agents_children.py claude (part cut_off, stand-in)`
- Where: hub-rs/src/services/fleet/wakes.rs:1241; fleet/lookout/reading.rs, transcript.rs; mcp/conversation.rs:3
- Before #225: limit and refusal: fails (run). "Stopped before": passes, as that notice is new
- PR 3: None

**N4. A chat that cannot be read is not reported everywhere** (The saved five)
- What: With chats.db unopenable only /conversation says why. find and search say 0 hits, handoff "no conversation recorded", get_transcript "Claude-only". With one damaged page, search leaves the chat out without a word.
- Steps: `store.py unopenable; store.py damaged`
- Where: claudemon/src/daemon/api/conversation.rs:1016 (the one caller of withheld); api/search.rs:229, 237; hub-rs/src/services/sessions/service/handlers.rs:405
- Before #225: not comparable: no chats.db
- PR 3: Will hold for Claude and Codex too
- PR 3 checked: Still there, and now for Claude and Codex too: P5.

**N5. The terminal app, /m and /remote do not say that chats are not saved** (All)
- What: The native app and /m-next do.
- Steps: `apps_unsaved.py; web_misc.py unsaved`
- Where: chatsProblem is not read in tui/src, assets/web/mobile.html, remote.html
- Before #225: not comparable: the notice is new
- PR 3: None
- PR 3 checked: Fixed in the terminal app. /m and /remote still do not say so.

**N6. /m-next left open can keep a cut answer after a restart** (OpenCode seen)
- What: The page compares seq, never epoch. If the engine rewrites an item under the same seq, only a reload helps. Not every run: 1 of 2 on the new head.
- Steps: `web_misc.py down opencode`
- Where: hub-rs/assets/web/m-next/js/store.js:1382
- Before #225: not comparable: the session does not survive there
- PR 3: May reach Claude and Codex once their seq goes on
- PR 3 checked: Reaches Codex now: P1.

### C. Older than #225

**O1. History does not know the first prompt** (All but Claude)
- What: Sessions are untitled and cannot be found by what was asked. Prompt and tool counts are 0, so a handoff brief says "Tool calls made: 0" and notify_when misses turns shorter than about 3 s.
- Steps: `matrix.py <provider>; agents_notify.py codex`
- Where: claudemon/src/providers/claude_stream/translate.rs:338 is the only live caller of raise_use; hub-rs/src/services/fleet/thresholds.rs (moment)
- Before #225: fails (run)
- PR 3: Codex may change. chats.db already has the data.
- PR 3 checked: Still there for all but Claude.

**O2. A place kept in a Claude or Codex chat is wrong after a restart** (Claude, Codex)
- What: Juno's catch-up repeats old turns, later leaves out new ones with no sign of a gap. get_conversation sinceSeq returns nothing, also from a linked machine.
- Steps: `juno_cursor.py claude | codex; agents_tools.py claude codex; linked_extra.py`
- Where: hub-rs/src/services/fleet/lookout/reading.rs:383; the live log counts pieces, the file replay counts items
- Before #225: fails (run)
- PR 3: Changes. Also test cursors from before the update.
- PR 3 checked: Fixed, but for one rare Codex case: P13.

**O3. Juno writes no catch-up or summary for a custom (ACP) agent** (ACP)
- What: "the summary could not be written: unsupported" on default settings. Works with summaryProvider: claude.
- Steps: `juno_threads.py acp`
- Where: hub-rs/src/services/shell/provider_utilities/text.rs:111, 137
- Before #225: fails (run)
- PR 3: None

**O4. A stopped Copilot chat cannot be resumed by Juno or the native app** (Copilot)
- What: lookout.resume refuses, native says "This provider can't be resumed from here". An ordinary resume and /m-next work.
- Steps: `juno_threads.py copilot; apps_native_act.py copilot`
- Where: hub-rs/src/services/fleet/lookout/resume.rs:57; claudemon/src/daemon/spawn.rs:885; crates/workspacer-kernel/src/provider.rs:65
- Before #225: fails (read)
- PR 3: None

**O5. Files an agent changed are missed** (All but Claude)
- What: Each reader knows only some tools and field names: Juno's digest, "Files modified" in a brief, the terminal app's Changes pane, /m, a phone with a triage token and the timeline plugin.
- Steps: `juno_files.py; handoff_brief.py copilot; apps_tui_act.py copilot; web_act.py copilot edits`
- Where: lookout/reading.rs:127; claudemon/src/session/handoff.rs:54, 306; tui/src/types.rs:1558, 1609; mobile.html:1963; transcript-timeline/ui/index.html:277
- Before #225: fails (run: Juno, web)
- PR 3: Codex may change. A job for the schema of item kinds.
- PR 3 checked: Still there on the web pages for Codex.

**O6. Subagents have no saved chat** (All but Claude)
- What: Codex: list and chat are gone after a restart. Copilot, OpenCode: listed, but the chat is always 404. ACP: never listed. Claude's still come from its own file.
- Steps: `agents_subagents.py codex copilot opencode acp`
- Where: claudemon/src/daemon/api/conversation.rs:1136, 1157; chats.db agent_id is never filled
- Before #225: fails (run)
- PR 3: Needs a decision
- PR 3 checked: Fixed for Codex.

**O7. A turn that ends while no engine runs is not recorded as ended** (Codex, OpenCode)
- What: The reply is in the chat, but lastTurn stays empty. A job on Codex cut this way is "running" for ever.
- Steps: `agents_away.py codex opencode; agents_apps.py jobs. Let OpenCode finish its first install before the kill, or N1 hits`
- Where: hub-rs/src/services/scheduling/jobs/follow.rs:174 needs lastTurn
- Before #225: Codex fails (run); OpenCode not comparable
- PR 3: Repeat for Codex
- PR 3 checked: Fixed for Codex.

**O8. The terminal app, /m and /remote cannot write to an ended or paused chat** (All)
- What: 409, though the hub can resume it. /remote also loses the text.
- Steps: `web_act.py <p> resume; apps_tui_act.py <p>`
- Where: tui/src/bus.rs:412; mobile.html:3979; remote.html:615
- Before #225: fails (read)
- PR 3: None
- PR 3 checked: Still there.

**O9. Whole reads stop at the newest 5,000 items without a mark** (All)
- What: sessions.transcript, get_transcript and workspacer logs begin in the middle of a longer chat and do not say so. Paging, find, search and handoff are complete.
- Steps: `store.py long (6,202 items, stand-in)`
- Where: hub-rs/src/services/sessions/service/handlers.rs:405
- Before #225: not run
- PR 3: None

**O10. Push "landed" never has the reply** (All)
- What: The notification says only "Ran for 3s".
- Steps: `agents_apps.py push`
- Where: hub-rs/src/services/topology/push/watch.rs:475 reads a field no row has
- Before #225: fails (run)
- PR 3: None

**O11. Usage and plan of an ACP agent go back on resume** (ACP, Antigravity stand-in)
- What: Cost 4.0 becomes 0.5, tokens 315 become 109. The plan is gone from the row after a stop and restart, for OpenCode after any restart. The saved chat has the plan.
- Steps: `handoff_plan.py acp | mine | opencode`
- Where: claudemon/src/providers/acp/driver.rs:853, 1238; opencode/taken.rs:299, 365
- Before #225: ACP fails (run); OpenCode not comparable
- PR 3: None

**O12. An agent started on a linked machine never reports back** (Claude, Codex tested)
- What: The parent hears nothing: no reply, no result, no "stopped". It can read the child with get_conversation.
- Steps: `linked_spawn.py claude codex`
- Where: hub-rs/src/services/fleet/wakes.rs:108, 179; fleet/progress.rs:39, 80: remote is set only in tests
- Before #225: fails (run)
- PR 3: None
- PR 3 checked: Fixed, when both machines have this version.

**O13. Starting an agent on a linked machine is refused as "not authenticated"** (All but Claude; Codex with an API key)
- What: Only claude and codex are asked for their sign-in, the rest count as not signed in.
- Steps: `linked_spawn.py copilot antigravity acp`
- Where: hub-rs/src/services/topology/remote_dispatch/origin.rs:246
- Before #225: fails (read)
- PR 3: None
- PR 3 checked: Fixed.

**O14. A moved session's digest names a file the other machine does not have** (Claude, Codex, Copilot, Antigravity)
- What: Long requests are cut to 240 characters and the full text stays behind.
- Steps: `linked_extra.py`
- Where: hub-rs/src/services/topology/session_move/host.rs (brief); claudemon/src/session/handoff.rs:434
- Before #225: fails (read)
- PR 3: None
- PR 3 checked: Still there.

**O15. Reads do not mention a linked machine they left out** (All)
- What: list_agents says [] with the machine down. Search, History and ps --all cover one machine and do not say so.
- Steps: `linked_reads.py`
- Where: hub-rs/src/mcp/fleet.rs:16
- Before #225: fails (read)
- PR 3: None
- PR 3 checked: Still there.

**O16. Two tool calls with one id are mixed up** (Claude, Codex, Copilot, Pi; native also OpenCode)
- What: Both are saved. The terminal app drops the second, native opens the wrong one.
- Steps: `apps_same_id.py`
- Where: tui/src/types.rs:1383; native/src/ui/conversation/tools.rs:9
- Before #225: saved right (run); the apps by reading
- PR 3: None
- PR 3 checked: Still there.

**O17. S in the terminal app uses the Claude profile for every provider** (Codex, Copilot)
- What: Codex and Copilot start with Claude's model. With --direct, claude --resume is started for them.
- Steps: `apps_wrong_resume.py`
- Where: tui/src/bus.rs:585, 600; app/input/dialogs.rs:559
- Before #225: fails (read)
- PR 3: None
- PR 3 checked: Fixed.

**O18. History on /m-next keeps Delete off for a stopped session** (All)
- What: Its label is "Finished", which does not count as stopped until the chat is opened.
- Steps: `web_act.py <p> delete`
- Where: m-next/js/views/history.js:163
- Before #225: fails (run)
- PR 3: None
- PR 3 checked: Still there.

**O19. The timeline plugin repeats a streamed answer** (All that stream)
- What: Every poll adds the grown answer as a new block. It never reconnects after a hub restart.
- Steps: `web_live.py copilot`
- Where: plugins/examples/transcript-timeline/ui/index.html:389
- Before #225: fails (run)
- PR 3: None
- PR 3 checked: Still there.

**O21. A search finds nothing once Claude's own files are gone** (Claude)
- What: The chat itself still reads, from History's copy.
- Steps: `matrix.py claude, phase "files gone"`
- Where: claudemon/src/daemon/api/search.rs (locate)
- Before #225: not run
- PR 3: Changes
- PR 3 checked: Fixed.

**O22. A Copilot chat from before the update stays empty** (Copilot)
- What: Sessions that ended before the update show an empty chat. Pi and ACP fill it on resume, Copilot does not.
- Steps: `store.py upgrade copilot`
- Where: claudemon/src/providers/copilot.rs (replay_history)
- Before #225: main has no stopped Copilot chat either
- PR 3: The import of old chats

**O23. Copilot forgets without saying so** (Copilot)
- What: With ~/.copilot gone a resumed agent knows nothing and the chat looks whole. OpenCode, Pi and ACP show a notice.
- Steps: `handoff_resume.py copilot`
- Where: claudemon/src/providers/copilot.rs
- Before #225: not run
- PR 3: None

**O24. /m-next jumps to the end after a restart while you read older text** (Codex)
- What: Scroll position 300 becomes 1547, 3 of 3.
- Steps: `web_misc.py scroll codex`
- Where: m-next/js/store.js:1382 (starts over when seq goes back)
- Before #225: not run
- PR 3: May change
- PR 3 checked: Fixed.

**O25. A long stopped Codex chat is read from its last 8 MB** (Codex)
- What: Juno's reader is told that older entries were not read. Deliberate today.
- Steps: `juno_long.py codex`
- Where: claudemon/src/providers/codex_rollout.rs:696
- Before #225: not run
- PR 3: Changes
- PR 3 checked: Fixed.

**O26. A job cannot start a custom (ACP) agent** (ACP)
- What: "an acp launch needs acpAgent". Not about chats.
- Steps: `agents_apps.py jobs`
- Where: hub-rs/src/services/scheduling/work_queue/model.rs:235
- Before #225: fails (run)
- PR 3: None

### Smaller

- The title of a Codex or Copilot session whose first turn was cut by a kill stays pending until the row changes (sessions/service/titles.rs; cause read, not proved).
- sessions.compact on OpenCode over ACP is accepted, then errors after about 85 s. Cause not found.
- Copilot: any line on stderr becomes an error item in the saved chat ("Package extraction took 5170ms").
- The notice "does not accept HTTP MCP servers" is saved again at every resume (acp/driver.rs:841). New with saving.
- Codex, OpenCode, Pi, ACP: a stopped session shows no tokens after a restart until it is resumed.
- OpenCode is listed twice for one subagent while it runs (opencode.rs:192, 221).
- /m-next: no model menu for ACP (views/island.js:185); reasoning is never shown; "Took 0s" under long answers (views/transcript.js:585).
- Claude in a terminal: a message of several lines from /m-next comes back wrapped in <pasted_content> beside a second bubble.
- Native: Copilot is no handoff target and has no Start fresh or model page.
- sessions.endAndResume ends an OpenCode or Pi agent, then the hub refuses to resume it (spawn_plan.rs:265).
- A move with a summary brief that could not be written uses the digest and does not say so (session_move/host.rs).

## One row per feature and provider

P = pass, F = fail (with its defect), - = not tested, x = not offered or does not apply. "After restart" is `kill -9` of the engine and a new start. Antigravity: stand-in. All others: real CLI, fake model.

| Area | Feature | Provider | Running | Stopped | After restart | Test | Commit |
|---|---|---|---|---|---|---|---|
| Engine | Read a chat, order, paging | Claude | P | P | P | matrix.py | d72a3dda |
| Engine | Read a chat, order, paging | Codex | P | P | P | matrix.py | d72a3dda |
| Engine | Read a chat, order, paging | Copilot | P | P | P | matrix.py | d72a3dda |
| Engine | Read a chat, order, paging | OpenCode | P | P | P | matrix.py | d72a3dda |
| Engine | Read a chat, order, paging | Pi | P | P | P | matrix.py | d72a3dda |
| Engine | Read a chat, order, paging | Antigravity | P | P | P | matrix.py | d72a3dda |
| Engine | Read a chat, order, paging | ACP | P | P | P | matrix.py | d72a3dda |
| Engine | Read a chat with the provider's own files deleted | Claude | x | P | P | matrix.py, phase "files gone" | d72a3dda |
| Engine | Read a chat with the provider's own files deleted | Codex | x | P | P | matrix.py, phase "files gone" | d72a3dda |
| Engine | Read a chat with the provider's own files deleted | Copilot | x | P | P | matrix.py, phase "files gone" | d72a3dda |
| Engine | Read a chat with the provider's own files deleted | OpenCode | x | P | P | matrix.py, phase "files gone" | d72a3dda |
| Engine | Read a chat with the provider's own files deleted | Pi | x | P | P | matrix.py, phase "files gone" | d72a3dda |
| Engine | Read a chat with the provider's own files deleted | Antigravity | x | P | P | matrix.py, phase "files gone" | d72a3dda |
| Engine | Read a chat with the provider's own files deleted | ACP | x | P | P | matrix.py, phase "files gone" | d72a3dda |
| Engine | Find in a chat, search all chats | Claude | P | P | P (O21) | matrix.py | d72a3dda |
| Engine | Find in a chat, search all chats | Codex | P | P | P | matrix.py | d72a3dda |
| Engine | Find in a chat, search all chats | Copilot | P | P | P | matrix.py | d72a3dda |
| Engine | Find in a chat, search all chats | OpenCode | P | P | P | matrix.py | d72a3dda |
| Engine | Find in a chat, search all chats | Pi | P | P | P | matrix.py | d72a3dda |
| Engine | Find in a chat, search all chats | Antigravity | P | P | P | matrix.py | d72a3dda |
| Engine | Find in a chat, search all chats | ACP | P | P | P | matrix.py | d72a3dda |
| Engine | History by first prompt | Claude | P | P | P | matrix.py | d72a3dda |
| Engine | History by first prompt | Codex | F | F | F O1 | matrix.py | d72a3dda |
| Engine | History by first prompt | Copilot | F | F | F O1 | matrix.py | d72a3dda |
| Engine | History by first prompt | OpenCode | F | F | F O1 | matrix.py | d72a3dda |
| Engine | History by first prompt | Pi | F | F | F O1 | matrix.py | d72a3dda |
| Engine | History by first prompt | Antigravity | F | F | F O1 | matrix.py | d72a3dda |
| Engine | History by first prompt | ACP | F | F | F O1 | matrix.py | d72a3dda |
| Engine | Engine killed in the middle of an answer | Claude | x | P | F K1 | store.py midturn, agents_midreply.py | d72a3dda |
| Engine | Engine killed in the middle of an answer | Codex | x | P | F K1 | store.py midturn, agents_midreply.py | d72a3dda |
| Engine | Engine killed in the middle of an answer | Copilot | x | P | P | store.py midturn, agents_midreply.py | d72a3dda |
| Engine | Engine killed in the middle of an answer | OpenCode | x | P | P (N1) | store.py midturn, agents_midreply.py | d72a3dda |
| Engine | Engine killed in the middle of an answer | Pi | x | P | P | store.py midturn, agents_midreply.py | d72a3dda |
| Engine | Engine killed in the middle of an answer | Antigravity | x | P | P | store.py midturn, agents_midreply.py | d72a3dda |
| Engine | Engine killed in the middle of an answer | ACP | x | P | P | store.py midturn, agents_midreply.py | d72a3dda |
| Engine | Agent in a terminal: the first answer | Claude | P | P | P | store.py terminal, matrix.py -pty, web_misc.py terminal | d72a3dda |
| Engine | Agent in a terminal: the first answer | Codex | F | P | P K8 | store.py terminal, matrix.py -pty, web_misc.py terminal | d72a3dda |
| Engine | Agent in a terminal: the first answer | Copilot | x | x | x | store.py terminal, matrix.py -pty, web_misc.py terminal | d72a3dda |
| Engine | Agent in a terminal: the first answer | OpenCode | x | x | x | store.py terminal, matrix.py -pty, web_misc.py terminal | d72a3dda |
| Engine | Agent in a terminal: the first answer | Pi | P | P | P | store.py terminal, matrix.py -pty, web_misc.py terminal | d72a3dda |
| Engine | Agent in a terminal: the first answer | Antigravity | x | x | x | store.py terminal, matrix.py -pty, web_misc.py terminal | d72a3dda |
| Engine | Agent in a terminal: the first answer | ACP | x | x | x | store.py terminal, matrix.py -pty, web_misc.py terminal | d72a3dda |
| Engine | Turn that ends while no engine runs: reply kept | Claude | x | x | P | agents_away.py | 9460d267 |
| Engine | Turn that ends while no engine runs: reply kept | Codex | x | x | P | agents_away.py | d72a3dda |
| Engine | Turn that ends while no engine runs: reply kept | Copilot | x | x | P | agents_away.py | 9460d267 |
| Engine | Turn that ends while no engine runs: reply kept | OpenCode | x | x | P | agents_away.py | d72a3dda |
| Engine | Turn that ends while no engine runs: reply kept | Pi | x | x | P | agents_away.py | 9460d267 |
| Engine | Turn that ends while no engine runs: reply kept | Antigravity | x | x | P | agents_away.py | 9460d267 |
| Engine | Turn that ends while no engine runs: reply kept | ACP | x | x | P | agents_away.py | 9460d267 |
| Engine | Turn that ends while no engine runs: recorded as ended (lastTurn) | Claude | x | x | P | agents_away.py | 9460d267 |
| Engine | Turn that ends while no engine runs: recorded as ended (lastTurn) | Codex | x | x | F O7 | agents_away.py | d72a3dda |
| Engine | Turn that ends while no engine runs: recorded as ended (lastTurn) | Copilot | x | x | P | agents_away.py | 9460d267 |
| Engine | Turn that ends while no engine runs: recorded as ended (lastTurn) | OpenCode | x | x | F O7 | agents_away.py | d72a3dda |
| Engine | Turn that ends while no engine runs: recorded as ended (lastTurn) | Pi | x | x | P | agents_away.py | 9460d267 |
| Engine | Turn that ends while no engine runs: recorded as ended (lastTurn) | Antigravity | x | x | P | agents_away.py | 9460d267 |
| Engine | Turn that ends while no engine runs: recorded as ended (lastTurn) | ACP | x | x | P | agents_away.py | 9460d267 |
| Engine | Chats go on after an update from main, agent running | Claude | P | x | P | store.py upgrade, handoff_upgrade.py | 9460d267 |
| Engine | Chats go on after an update from main, agent running | Codex | P | x | P | store.py upgrade, handoff_upgrade.py | 9460d267 |
| Engine | Chats go on after an update from main, agent running | Copilot | P | x | P | store.py upgrade, handoff_upgrade.py | d72a3dda |
| Engine | Chats go on after an update from main, agent running | OpenCode | - (cannot run on main) | - (cannot run on main) | - (cannot run on main) | store.py upgrade, handoff_upgrade.py | 9460d267 |
| Engine | Chats go on after an update from main, agent running | Pi | P | x | P | store.py upgrade, handoff_upgrade.py | d72a3dda |
| Engine | Chats go on after an update from main, agent running | Antigravity | P | x | P | store.py upgrade, handoff_upgrade.py | 9460d267 |
| Engine | Chats go on after an update from main, agent running | ACP | P | x | P | store.py upgrade, handoff_upgrade.py | 9460d267 |
| Engine | Session that ended before an update from main: its chat | Claude | x | P | P | store.py upgrade, handoff_upgrade.py | 9460d267 |
| Engine | Session that ended before an update from main: its chat | Codex | x | P | P | store.py upgrade, handoff_upgrade.py | 9460d267 |
| Engine | Session that ended before an update from main: its chat | Copilot | x | F | F O22 | store.py upgrade, handoff_upgrade.py | d72a3dda |
| Engine | Session that ended before an update from main: its chat | OpenCode | - (cannot run on main) | - (cannot run on main) | - (cannot run on main) | store.py upgrade, handoff_upgrade.py | 9460d267 |
| Engine | Session that ended before an update from main: its chat | Pi | x | empty until resumed | P | store.py upgrade, handoff_upgrade.py | d72a3dda |
| Engine | Session that ended before an update from main: its chat | Antigravity | x | empty until resumed | P | store.py upgrade, handoff_upgrade.py | 9460d267 |
| Engine | Session that ended before an update from main: its chat | ACP | x | empty until resumed | P | store.py upgrade, handoff_upgrade.py | 9460d267 |
| Juno | A question to a thread | Claude | P | P | P | juno_threads.py | 9460d267 |
| Juno | A question to a thread | Codex | P | P | P | juno_threads.py | 9460d267 |
| Juno | A question to a thread | Copilot | P | P | P | juno_threads.py | d72a3dda |
| Juno | A question to a thread | OpenCode | P | P | P | juno_threads.py | 9460d267 |
| Juno | A question to a thread | Pi | P | P | P | juno_threads.py | 9460d267 |
| Juno | A question to a thread | Antigravity | P | P | P | juno_threads.py | 9460d267 |
| Juno | A question to a thread | ACP | P | P | P | juno_threads.py | d72a3dda |
| Juno | First catch-up and running summary | Claude | P | P | P | juno_threads.py | 9460d267 |
| Juno | First catch-up and running summary | Codex | P | P | P | juno_threads.py | 9460d267 |
| Juno | First catch-up and running summary | Copilot | P | P | P | juno_threads.py | d72a3dda |
| Juno | First catch-up and running summary | OpenCode | P | P | P | juno_threads.py | 9460d267 |
| Juno | First catch-up and running summary | Pi | P | P | P | juno_threads.py | 9460d267 |
| Juno | First catch-up and running summary | Antigravity | P | P | P | juno_threads.py | 9460d267 |
| Juno | First catch-up and running summary | ACP | F | F | F O3 | juno_threads.py | d72a3dda |
| Juno | Next catch-up starts where the last ended | Claude | P | - | F O2 | juno_cursor.py | d72a3dda |
| Juno | Next catch-up starts where the last ended | Codex | P | - | F O2 | juno_cursor.py | d72a3dda |
| Juno | Next catch-up starts where the last ended | Copilot | P | P | P | juno_cursor.py | 9460d267 |
| Juno | Next catch-up starts where the last ended | OpenCode | P | P | P | juno_cursor.py | 9460d267 |
| Juno | Next catch-up starts where the last ended | Pi | P | P | P | juno_cursor.py | 9460d267 |
| Juno | Next catch-up starts where the last ended | Antigravity | P | P | P | juno_cursor.py | 9460d267 |
| Juno | Next catch-up starts where the last ended | ACP | P | P | P (with summaryProvider: claude) | juno_cursor.py | 9460d267 |
| Juno | Files a thread edited, in the digest | Claude | P | P | P | juno_files.py | 9460d267 |
| Juno | Files a thread edited, in the digest | Codex | P | F | F O5 | juno_files.py | d72a3dda |
| Juno | Files a thread edited, in the digest | Copilot | F | F | F O5 (create) | juno_files.py | d72a3dda |
| Juno | Files a thread edited, in the digest | OpenCode | P | P | P | juno_files.py | 9460d267 |
| Juno | Files a thread edited, in the digest | Pi | P | P | P | juno_files.py | 9460d267 |
| Juno | Files a thread edited, in the digest | Antigravity | - | - | - | juno_files.py | 9460d267 |
| Juno | Files a thread edited, in the digest | ACP | F | F | F K5 | juno_files.py | d72a3dda |
| Juno | Fleet picture, briefing | Claude | P | P | P | juno_threads.py | 9460d267 |
| Juno | Fleet picture, briefing | Codex | P | P | P | juno_threads.py | 9460d267 |
| Juno | Fleet picture, briefing | Copilot | P | P | P | juno_threads.py | d72a3dda |
| Juno | Fleet picture, briefing | OpenCode | P | P | P | juno_threads.py | 9460d267 |
| Juno | Fleet picture, briefing | Pi | P | P | P | juno_threads.py | 9460d267 |
| Juno | Fleet picture, briefing | Antigravity | P | P | P | juno_threads.py | 9460d267 |
| Juno | Fleet picture, briefing | ACP | P | P | P | juno_threads.py | d72a3dda |
| Juno | Last words when a message was left waiting | Claude | - | P | - | juno_notices.py | 9460d267 |
| Juno | Last words when a message was left waiting | Codex | - | P | - | juno_notices.py | 9460d267 |
| Juno | Last words when a message was left waiting | Copilot | - | F | - N3 | juno_notices.py | d72a3dda |
| Juno | Last words when a message was left waiting | OpenCode | - | F | - N3 | juno_notices.py | 9460d267 |
| Juno | Last words when a message was left waiting | Pi | - | F | - N3 | juno_notices.py | d72a3dda |
| Juno | Last words when a message was left waiting | Antigravity | - | F | - N3 | juno_notices.py | 9460d267 |
| Juno | Last words when a message was left waiting | ACP | - | F | - N3 | juno_notices.py | 9460d267 |
| Juno | Pick a stopped thread up again | Claude | x | P | P | juno_threads.py | 9460d267 |
| Juno | Pick a stopped thread up again | Codex | x | P | P | juno_threads.py | 9460d267 |
| Juno | Pick a stopped thread up again | Copilot | x | F | F O4 | juno_threads.py | d72a3dda |
| Juno | Pick a stopped thread up again | OpenCode | x (hub refuses) | x (hub refuses) | x (hub refuses) | juno_threads.py | 9460d267 |
| Juno | Pick a stopped thread up again | Pi | x (hub refuses) | x (hub refuses) | x (hub refuses) | juno_threads.py | 9460d267 |
| Juno | Pick a stopped thread up again | Antigravity | x | P | P | juno_threads.py | 9460d267 |
| Juno | Pick a stopped thread up again | ACP | x | P | P | juno_threads.py | d72a3dda |
| Juno | Juno's own chat, reactions, recap | Claude | P | P | P recap 2 of 3 (O2) | juno_self.py | 9460d267 |
| Juno | Juno's own chat, reactions, recap | Codex | P | P | P | juno_self.py | 9460d267 |
| Juno | Juno's own chat, reactions, recap | Copilot | P | P | P | juno_self.py | 9460d267 |
| Juno | Juno's own chat, reactions, recap | OpenCode | x | x | x | juno_self.py | 9460d267 |
| Juno | Juno's own chat, reactions, recap | Pi | x | x | x | juno_self.py | 9460d267 |
| Juno | Juno's own chat, reactions, recap | Antigravity | P | P | P | juno_self.py | 9460d267 |
| Juno | Juno's own chat, reactions, recap | ACP | - | - | - | juno_self.py | 9460d267 |
| MCP | get_conversation, get_transcript, get_snapshot, list_agents | Claude | P | P | P | agents_tools.py, matrix.py | d72a3dda |
| MCP | get_conversation, get_transcript, get_snapshot, list_agents | Codex | P | P | P | agents_tools.py, matrix.py | d72a3dda |
| MCP | get_conversation, get_transcript, get_snapshot, list_agents | Copilot | P | P | P | agents_tools.py, matrix.py | d72a3dda |
| MCP | get_conversation, get_transcript, get_snapshot, list_agents | OpenCode | P | P | P | agents_tools.py, matrix.py | d72a3dda |
| MCP | get_conversation, get_transcript, get_snapshot, list_agents | Pi | P | P | P | agents_tools.py, matrix.py | d72a3dda |
| MCP | get_conversation, get_transcript, get_snapshot, list_agents | Antigravity | P | P | P | agents_tools.py, matrix.py | d72a3dda |
| MCP | get_conversation, get_transcript, get_snapshot, list_agents | ACP | P | P | P | agents_tools.py, matrix.py | d72a3dda |
| MCP | get_conversation sinceSeq kept from before | Claude | P | F | F O2 | agents_tools.py | d72a3dda |
| MCP | get_conversation sinceSeq kept from before | Codex | P | F | F O2 | agents_tools.py | d72a3dda |
| MCP | get_conversation sinceSeq kept from before | Copilot | P | P | P | agents_tools.py | 9460d267 |
| MCP | get_conversation sinceSeq kept from before | OpenCode | P | P | P | agents_tools.py | 9460d267 |
| MCP | get_conversation sinceSeq kept from before | Pi | P | P | P | agents_tools.py | 9460d267 |
| MCP | get_conversation sinceSeq kept from before | Antigravity | P | P | P | agents_tools.py | 9460d267 |
| MCP | get_conversation sinceSeq kept from before | ACP | P | P | P | agents_tools.py | 9460d267 |
| MCP | workspacer mcp: read, transcript, list, wait | Claude | P | P | P | agents_cli.py, matrix.py | d72a3dda |
| MCP | workspacer mcp: read, transcript, list, wait | Codex | P | P | P | agents_cli.py, matrix.py | d72a3dda |
| MCP | workspacer mcp: read, transcript, list, wait | Copilot | P | P | P | agents_cli.py, matrix.py | d72a3dda |
| MCP | workspacer mcp: read, transcript, list, wait | OpenCode | P | P | P | agents_cli.py, matrix.py | d72a3dda |
| MCP | workspacer mcp: read, transcript, list, wait | Pi | P | P | P | agents_cli.py, matrix.py | d72a3dda |
| MCP | workspacer mcp: read, transcript, list, wait | Antigravity | P | P | P | agents_cli.py, matrix.py | d72a3dda |
| MCP | workspacer mcp: read, transcript, list, wait | ACP | P | P | P | agents_cli.py, matrix.py | d72a3dda |
| MCP | @ mention of a chat, read by an agent | Claude | P | P | P | agents_apps.py mentions | 9460d267 |
| MCP | @ mention of a chat, read by an agent | Codex | P | P | P | agents_apps.py mentions | 9460d267 |
| MCP | @ mention of a chat, read by an agent | Copilot | P | P | P | agents_apps.py mentions | 9460d267 |
| MCP | @ mention of a chat, read by an agent | OpenCode | P | P | P | agents_apps.py mentions | 9460d267 |
| MCP | @ mention of a chat, read by an agent | Pi | P | P | P | agents_apps.py mentions | 9460d267 |
| MCP | @ mention of a chat, read by an agent | Antigravity | P | P | P | agents_apps.py mentions | 9460d267 |
| MCP | @ mention of a chat, read by an agent | ACP | P | P | P | agents_apps.py mentions | 9460d267 |
| MCP | notify_when finished, turn over 3 s | Claude | P | x | F K1 | agents_notify.py | 9460d267 |
| MCP | notify_when finished, turn over 3 s | Codex | P | x | F K1 | agents_notify.py | d72a3dda |
| MCP | notify_when finished, turn over 3 s | Copilot | P | x | P | agents_notify.py | 9460d267 |
| MCP | notify_when finished, turn over 3 s | OpenCode | P | x | P | agents_notify.py | 9460d267 |
| MCP | notify_when finished, turn over 3 s | Pi | P | x | P | agents_notify.py | 9460d267 |
| MCP | notify_when finished, turn over 3 s | Antigravity | P | x | P | agents_notify.py | 9460d267 |
| MCP | notify_when finished, turn over 3 s | ACP | P | x | P | agents_notify.py | 9460d267 |
| MCP | notify_when finished, turn under 3 s | Claude | P | x | - | agents_notify.py | 9460d267 |
| MCP | notify_when finished, turn under 3 s | Codex | F | x | - O1 | agents_notify.py | d72a3dda |
| MCP | notify_when finished, turn under 3 s | Copilot | F | x | - O1 | agents_notify.py | 9460d267 |
| MCP | notify_when finished, turn under 3 s | OpenCode | F | x | - O1 | agents_notify.py | 9460d267 |
| MCP | notify_when finished, turn under 3 s | Pi | F | x | - O1 | agents_notify.py | 9460d267 |
| MCP | notify_when finished, turn under 3 s | Antigravity | F | x | - O1 | agents_notify.py | 9460d267 |
| MCP | notify_when finished, turn under 3 s | ACP | F | x | - O1 | agents_notify.py | 9460d267 |
| CLI | logs, logs -f, ps -a, wait, send --wait | Claude | P | P | F K1 (cut answer only) | agents_cli.py, matrix.py | d72a3dda |
| CLI | logs, logs -f, ps -a, wait, send --wait | Codex | P | P | F K1 (cut answer only) | agents_cli.py, matrix.py | d72a3dda |
| CLI | logs, logs -f, ps -a, wait, send --wait | Copilot | P | P | P | agents_cli.py, matrix.py | d72a3dda |
| CLI | logs, logs -f, ps -a, wait, send --wait | OpenCode | P | P | P | agents_cli.py, matrix.py | d72a3dda |
| CLI | logs, logs -f, ps -a, wait, send --wait | Pi | P | P | P | agents_cli.py, matrix.py | d72a3dda |
| CLI | logs, logs -f, ps -a, wait, send --wait | Antigravity | P | P | P | agents_cli.py, matrix.py | d72a3dda |
| CLI | logs, logs -f, ps -a, wait, send --wait | ACP | P | P | P | agents_cli.py, matrix.py | d72a3dda |
| CLI | run, resume | Claude | P | P | P | agents_cli.py | 9460d267 |
| CLI | run, resume | Codex | P | P | P | agents_cli.py | 9460d267 |
| CLI | run, resume | Copilot | P | P | P | agents_cli.py | 9460d267 |
| CLI | run, resume | OpenCode | x (hub refuses) | x (hub refuses) | x (hub refuses) | agents_cli.py | 9460d267 |
| CLI | run, resume | Pi | x (hub refuses) | x (hub refuses) | x (hub refuses) | agents_cli.py | 9460d267 |
| CLI | run, resume | Antigravity | P | P | P | agents_cli.py | 9460d267 |
| CLI | run, resume | ACP | P | P | P | agents_cli.py | 9460d267 |
| Spawned agents | Parent told of the end, last reply, result; respawn_with | Claude | P | P | P | agents_children.py | d72a3dda |
| Spawned agents | Parent told of the end, last reply, result; respawn_with | Codex | P | P | P | agents_children.py | d72a3dda |
| Spawned agents | Parent told of the end, last reply, result; respawn_with | Copilot | P | P | P | agents_children.py | d72a3dda |
| Spawned agents | Parent told of the end, last reply, result; respawn_with | OpenCode | x (hub refuses) | x (hub refuses) | x (hub refuses) | agents_children.py | d72a3dda |
| Spawned agents | Parent told of the end, last reply, result; respawn_with | Pi | x (hub refuses) | x (hub refuses) | x (hub refuses) | agents_children.py | d72a3dda |
| Spawned agents | Parent told of the end, last reply, result; respawn_with | Antigravity | P | P | P | agents_children.py | d72a3dda |
| Spawned agents | Parent told of the end, last reply, result; respawn_with | ACP | P | P | P | agents_children.py | d72a3dda |
| Spawned agents | Parent told, when a limit or a refusal cut the turn off | Claude | - | - | - | agents_children.py, stand-in | d72a3dda |
| Spawned agents | Parent told, when a limit or a refusal cut the turn off | Codex | - | - | - | agents_children.py, stand-in | d72a3dda |
| Spawned agents | Parent told, when a limit or a refusal cut the turn off | Copilot | - | - | - | agents_children.py, stand-in | d72a3dda |
| Spawned agents | Parent told, when a limit or a refusal cut the turn off | OpenCode | x | x | x | agents_children.py, stand-in | d72a3dda |
| Spawned agents | Parent told, when a limit or a refusal cut the turn off | Pi | x | x | x | agents_children.py, stand-in | d72a3dda |
| Spawned agents | Parent told, when a limit or a refusal cut the turn off | Antigravity | - | - | - | agents_children.py, stand-in | d72a3dda |
| Spawned agents | Parent told, when a limit or a refusal cut the turn off | ACP | F | - | - N3 | agents_children.py, stand-in | d72a3dda |
| Spawned agents | Subagent's own chat | Claude | P | P | P | agents_subagents.py, web_misc.py subagent | 9460d267 |
| Spawned agents | Subagent's own chat | Codex | P | F | F O6 | agents_subagents.py, web_misc.py subagent | d72a3dda |
| Spawned agents | Subagent's own chat | Copilot | F | F | F O6 | agents_subagents.py, web_misc.py subagent | d72a3dda |
| Spawned agents | Subagent's own chat | OpenCode | F | F | F O6 | agents_subagents.py, web_misc.py subagent | d72a3dda |
| Spawned agents | Subagent's own chat | Pi | x | x | x | agents_subagents.py, web_misc.py subagent | 9460d267 |
| Spawned agents | Subagent's own chat | Antigravity | - | - | - | agents_subagents.py, web_misc.py subagent | 9460d267 |
| Spawned agents | Subagent's own chat | ACP | F | F | F O6 | agents_subagents.py, web_misc.py subagent | d72a3dda |
| Spawned agents | Parent's chat holds only its own words | Claude | P | P | P | agents_subagents.py | 9460d267 |
| Spawned agents | Parent's chat holds only its own words | Codex | F | P | P K4 | agents_subagents.py | d72a3dda |
| Spawned agents | Parent's chat holds only its own words | Copilot | P | P | P | agents_subagents.py | d72a3dda |
| Spawned agents | Parent's chat holds only its own words | OpenCode | P | P | P | agents_subagents.py | d72a3dda |
| Spawned agents | Parent's chat holds only its own words | Pi | x | x | x | agents_subagents.py | 9460d267 |
| Spawned agents | Parent's chat holds only its own words | Antigravity | - | - | - | agents_subagents.py | 9460d267 |
| Spawned agents | Parent's chat holds only its own words | ACP | P | P | P | agents_subagents.py | d72a3dda |
| Jobs and cards | Job: run output | Claude | P | x | P | agents_apps.py jobs | d72a3dda |
| Jobs and cards | Job: run output | Codex | P | x | F O7 | agents_apps.py jobs | d72a3dda |
| Jobs and cards | Job: run output | Copilot | P | x | P | agents_apps.py jobs | d72a3dda |
| Jobs and cards | Job: run output | OpenCode | x | x | x | agents_apps.py jobs | d72a3dda |
| Jobs and cards | Job: run output | Pi | x | x | x | agents_apps.py jobs | d72a3dda |
| Jobs and cards | Job: run output | Antigravity | P | x | P | agents_apps.py jobs | d72a3dda |
| Jobs and cards | Job: run output | ACP | F | x | F O26 | agents_apps.py jobs | d72a3dda |
| Jobs and cards | "Session finished" event gives the last reply | Claude | P | x | P | agents_apps.py | 9460d267 |
| Jobs and cards | "Session finished" event gives the last reply | Codex | P | x | P | agents_apps.py | 9460d267 |
| Jobs and cards | "Session finished" event gives the last reply | Copilot | P | x | P | agents_apps.py | 9460d267 |
| Jobs and cards | "Session finished" event gives the last reply | OpenCode | P | x | P | agents_apps.py | 9460d267 |
| Jobs and cards | "Session finished" event gives the last reply | Pi | P | x | P | agents_apps.py | 9460d267 |
| Jobs and cards | "Session finished" event gives the last reply | Antigravity | P | x | P | agents_apps.py | 9460d267 |
| Jobs and cards | "Session finished" event gives the last reply | ACP | P | x | P | agents_apps.py | 9460d267 |
| Jobs and cards | Automatic title | Claude | P | x | P | agents_apps.py titles | d72a3dda |
| Jobs and cards | Automatic title | Codex | P | x | late | agents_apps.py titles | d72a3dda |
| Jobs and cards | Automatic title | Copilot | P | x | late | agents_apps.py titles | d72a3dda |
| Jobs and cards | Automatic title | OpenCode | x | x | x | agents_apps.py titles | d72a3dda |
| Jobs and cards | Automatic title | Pi | x | x | x | agents_apps.py titles | d72a3dda |
| Jobs and cards | Automatic title | Antigravity | fallback | x | late | agents_apps.py titles | d72a3dda |
| Jobs and cards | Automatic title | ACP | fallback | x | fallback | agents_apps.py titles | d72a3dda |
| Jobs and cards | Board and its card in the chat | Claude | P | P | P | agents_apps.py boards | d72a3dda |
| Jobs and cards | Board and its card in the chat | Codex | P | P | P | agents_apps.py boards | d72a3dda |
| Jobs and cards | Board and its card in the chat | Copilot | P | P | P | agents_apps.py boards | d72a3dda |
| Jobs and cards | Board and its card in the chat | OpenCode | x | x | x | agents_apps.py boards | d72a3dda |
| Jobs and cards | Board and its card in the chat | Pi | x | x | x | agents_apps.py boards | d72a3dda |
| Jobs and cards | Board and its card in the chat | Antigravity | x | x | x | agents_apps.py boards | d72a3dda |
| Jobs and cards | Board and its card in the chat | ACP | P | P | P no summary K5 | agents_apps.py boards | d72a3dda |
| Jobs and cards | Push "landed" with the reply | Claude | F | x | - O10 | agents_apps.py push | d72a3dda |
| Jobs and cards | Push "landed" with the reply | Codex | F | x | - O10 | agents_apps.py push | d72a3dda |
| Jobs and cards | Push "landed" with the reply | Copilot | F | x | - O10 | agents_apps.py push | d72a3dda |
| Jobs and cards | Push "landed" with the reply | OpenCode | F | x | - O10 | agents_apps.py push | d72a3dda |
| Jobs and cards | Push "landed" with the reply | Pi | F | x | - O10 | agents_apps.py push | d72a3dda |
| Jobs and cards | Push "landed" with the reply | Antigravity | F | x | - O10 | agents_apps.py push | d72a3dda |
| Jobs and cards | Push "landed" with the reply | ACP | F | x | - O10 | agents_apps.py push | d72a3dda |
| Handoff | Brief and full transcript to another provider | Claude | P | P | P | handoff_brief.py, handoff_chain.py | 9460d267 |
| Handoff | Brief and full transcript to another provider | Codex | P | P | P | handoff_brief.py, handoff_chain.py | d72a3dda |
| Handoff | Brief and full transcript to another provider | Copilot | P | P | P | handoff_brief.py, handoff_chain.py | d72a3dda |
| Handoff | Brief and full transcript to another provider | OpenCode | P | P | P | handoff_brief.py, handoff_chain.py | 9460d267 |
| Handoff | Brief and full transcript to another provider | Pi | P | P | P | handoff_brief.py, handoff_chain.py | 9460d267 |
| Handoff | Brief and full transcript to another provider | Antigravity | P | P | P | handoff_brief.py, handoff_chain.py | 9460d267 |
| Handoff | Brief and full transcript to another provider | ACP | P | P | P | handoff_brief.py, handoff_chain.py | d72a3dda |
| Handoff | "Files modified" in the brief | Claude | P | P | P | handoff_brief.py | 9460d267 |
| Handoff | "Files modified" in the brief | Codex | P | F | F O5 | handoff_brief.py | d72a3dda |
| Handoff | "Files modified" in the brief | Copilot | F | F | F O5 | handoff_brief.py | d72a3dda |
| Handoff | "Files modified" in the brief | OpenCode | P | P | P | handoff_brief.py | 9460d267 |
| Handoff | "Files modified" in the brief | Pi | P | P | P | handoff_brief.py | 9460d267 |
| Handoff | "Files modified" in the brief | Antigravity | - | - | - | handoff_brief.py | 9460d267 |
| Handoff | "Files modified" in the brief | ACP | F | F | F K5 | handoff_brief.py | d72a3dda |
| Handoff | Resume with a message | Claude | x | P | P | handoff_resume.py | 9460d267 |
| Handoff | Resume with a message | Codex | x | P | P | handoff_resume.py | 9460d267 |
| Handoff | Resume with a message | Copilot | x | P | P | handoff_resume.py | d72a3dda |
| Handoff | Resume with a message | OpenCode | x | P | P | handoff_resume.py | d72a3dda |
| Handoff | Resume with a message | Pi | x | P | P | handoff_resume.py | d72a3dda |
| Handoff | Resume with a message | Antigravity | x | P | P | handoff_resume.py | 9460d267 |
| Handoff | Resume with a message | ACP | x | P | P | handoff_resume.py | 9460d267 |
| Handoff | Fork, fork from a message | Claude | P | P | P | handoff_cut.py | 9460d267 |
| Handoff | Fork, fork from a message | Codex | P | P | F K2 | handoff_cut.py | d72a3dda |
| Handoff | Fork, fork from a message | Copilot | x (Claude and Codex only) | x (Claude and Codex only) | x (Claude and Codex only) | handoff_cut.py | 9460d267 |
| Handoff | Fork, fork from a message | OpenCode | x (Claude and Codex only) | x (Claude and Codex only) | x (Claude and Codex only) | handoff_cut.py | 9460d267 |
| Handoff | Fork, fork from a message | Pi | x (Claude and Codex only) | x (Claude and Codex only) | x (Claude and Codex only) | handoff_cut.py | 9460d267 |
| Handoff | Fork, fork from a message | Antigravity | x (Claude and Codex only) | x (Claude and Codex only) | x (Claude and Codex only) | handoff_cut.py | 9460d267 |
| Handoff | Fork, fork from a message | ACP | x (Claude and Codex only) | x (Claude and Codex only) | x (Claude and Codex only) | handoff_cut.py | 9460d267 |
| Handoff | Undo from here, rewind files | Claude | P | x | P | handoff_cut.py | 9460d267 |
| Handoff | Undo from here, rewind files | Codex | P | F | F K3 | handoff_cut.py | d72a3dda |
| Handoff | Undo from here, rewind files | Copilot | x (Claude and Codex only) | x (Claude and Codex only) | x (Claude and Codex only) | handoff_cut.py | 9460d267 |
| Handoff | Undo from here, rewind files | OpenCode | x (Claude and Codex only) | x (Claude and Codex only) | x (Claude and Codex only) | handoff_cut.py | 9460d267 |
| Handoff | Undo from here, rewind files | Pi | x (Claude and Codex only) | x (Claude and Codex only) | x (Claude and Codex only) | handoff_cut.py | 9460d267 |
| Handoff | Undo from here, rewind files | Antigravity | x (Claude and Codex only) | x (Claude and Codex only) | x (Claude and Codex only) | handoff_cut.py | 9460d267 |
| Handoff | Undo from here, rewind files | ACP | x (Claude and Codex only) | x (Claude and Codex only) | x (Claude and Codex only) | handoff_cut.py | 9460d267 |
| Handoff | Chat begun in a terminal, continued | Claude | P | P | P | handoff_outside.py | 9460d267 |
| Handoff | Chat begun in a terminal, continued | Codex | P | P | F K2 | handoff_outside.py | d72a3dda |
| Handoff | Chat begun in a terminal, continued | Copilot | x (Claude and Codex only) | x (Claude and Codex only) | x (Claude and Codex only) | handoff_outside.py | 9460d267 |
| Handoff | Chat begun in a terminal, continued | OpenCode | x (Claude and Codex only) | x (Claude and Codex only) | x (Claude and Codex only) | handoff_outside.py | 9460d267 |
| Handoff | Chat begun in a terminal, continued | Pi | x (Claude and Codex only) | x (Claude and Codex only) | x (Claude and Codex only) | handoff_outside.py | 9460d267 |
| Handoff | Chat begun in a terminal, continued | Antigravity | x (Claude and Codex only) | x (Claude and Codex only) | x (Claude and Codex only) | handoff_outside.py | 9460d267 |
| Handoff | Chat begun in a terminal, continued | ACP | x (Claude and Codex only) | x (Claude and Codex only) | x (Claude and Codex only) | handoff_outside.py | 9460d267 |
| Handoff | Checkpoints and changes per turn | Claude | P | P | P | handoff_cut.py | 9460d267 |
| Handoff | Checkpoints and changes per turn | Codex | P | P | P | handoff_cut.py | d72a3dda |
| Handoff | Checkpoints and changes per turn | Copilot | P | P | P | handoff_cut.py | 9460d267 |
| Handoff | Checkpoints and changes per turn | OpenCode | P | P | P | handoff_cut.py | 9460d267 |
| Handoff | Checkpoints and changes per turn | Pi | P | P | P | handoff_cut.py | 9460d267 |
| Handoff | Checkpoints and changes per turn | Antigravity | P | P | P | handoff_cut.py | 9460d267 |
| Handoff | Checkpoints and changes per turn | ACP | P | P | P | handoff_cut.py | 9460d267 |
| Handoff | Usage and plan on the row | Claude | P | P | plan gone until resumed | handoff_plan.py, handoff_modes.py | 9460d267 |
| Handoff | Usage and plan on the row | Codex | P | P | P plan not tested | handoff_plan.py, handoff_modes.py | 9460d267 |
| Handoff | Usage and plan on the row | Copilot | P | P | plan gone | handoff_plan.py, handoff_modes.py | 9460d267 |
| Handoff | Usage and plan on the row | OpenCode | P | P | F O11 | handoff_plan.py, handoff_modes.py | d72a3dda |
| Handoff | Usage and plan on the row | Pi | P | P | P no plan tool | handoff_plan.py, handoff_modes.py | 9460d267 |
| Handoff | Usage and plan on the row | Antigravity | P | F on resume | F O11 | handoff_plan.py, handoff_modes.py | 9460d267 |
| Handoff | Usage and plan on the row | ACP | P | F on resume | F O11 | handoff_plan.py, handoff_modes.py | d72a3dda |
| Handoff | Delete from History | Claude | x | P | P | handoff_delete.py | 9460d267 |
| Handoff | Delete from History | Codex | x | F | F K7 | handoff_delete.py | d72a3dda |
| Handoff | Delete from History | Copilot | x | P | P | handoff_delete.py | 9460d267 |
| Handoff | Delete from History | OpenCode | x | P | P | handoff_delete.py | 9460d267 |
| Handoff | Delete from History | Pi | x | P | P | handoff_delete.py | 9460d267 |
| Handoff | Delete from History | Antigravity | x | P | P | handoff_delete.py | 9460d267 |
| Handoff | Delete from History | ACP | x | P | P | handoff_delete.py | 9460d267 |
| Linked machines | Read, find and search a chat of the other machine | Claude | P | P | P | linked_reads.py | 9460d267 |
| Linked machines | Read, find and search a chat of the other machine | Codex | P | P | P | linked_reads.py | 9460d267 |
| Linked machines | Read, find and search a chat of the other machine | Copilot | P | P | P | linked_reads.py | 9460d267 |
| Linked machines | Read, find and search a chat of the other machine | OpenCode | P | P | P | linked_reads.py | 9460d267 |
| Linked machines | Read, find and search a chat of the other machine | Pi | P | P | P | linked_reads.py | 9460d267 |
| Linked machines | Read, find and search a chat of the other machine | Antigravity | P | P | P | linked_reads.py | 9460d267 |
| Linked machines | Read, find and search a chat of the other machine | ACP | P | P | P | linked_reads.py | 9460d267 |
| Linked machines | Message, stop, handoff, delete there | Claude | P | P | P | linked_reads.py, linked_handoff.py | 9460d267 |
| Linked machines | Message, stop, handoff, delete there | Codex | P | P | P delete K7 | linked_reads.py, linked_handoff.py | 9460d267 |
| Linked machines | Message, stop, handoff, delete there | Copilot | P | P | P | linked_reads.py, linked_handoff.py | 9460d267 |
| Linked machines | Message, stop, handoff, delete there | OpenCode | P | P | P | linked_reads.py, linked_handoff.py | 9460d267 |
| Linked machines | Message, stop, handoff, delete there | Pi | P | P | P | linked_reads.py, linked_handoff.py | 9460d267 |
| Linked machines | Message, stop, handoff, delete there | Antigravity | P | P | P | linked_reads.py, linked_handoff.py | 9460d267 |
| Linked machines | Message, stop, handoff, delete there | ACP | P | P | P | linked_reads.py, linked_handoff.py | 9460d267 |
| Linked machines | Move a session | Claude | P | P | P digest cut O14 | linked_move.py | 9460d267 |
| Linked machines | Move a session | Codex | P | P | P digest cut O14 | linked_move.py | 9460d267 |
| Linked machines | Move a session | Copilot | P | P | P digest cut O14 | linked_move.py | 9460d267 |
| Linked machines | Move a session | OpenCode | x | x | x | linked_move.py | 9460d267 |
| Linked machines | Move a session | Pi | x | x | x | linked_move.py | 9460d267 |
| Linked machines | Move a session | Antigravity | P | P | P digest cut O14 | linked_move.py | 9460d267 |
| Linked machines | Move a session | ACP | x | x | x | linked_move.py | 9460d267 |
| Linked machines | Start an agent there | Claude | P | x | x | linked_spawn.py | d72a3dda |
| Linked machines | Start an agent there | Codex | P | x | x API key F O13 | linked_spawn.py | d72a3dda |
| Linked machines | Start an agent there | Copilot | F | x | x O13 | linked_spawn.py | d72a3dda |
| Linked machines | Start an agent there | OpenCode | F | x | x O13 | linked_spawn.py | 9460d267 |
| Linked machines | Start an agent there | Pi | F | x | x O13 | linked_spawn.py | 9460d267 |
| Linked machines | Start an agent there | Antigravity | F | x | x O13 | linked_spawn.py | d72a3dda |
| Linked machines | Start an agent there | ACP | F | x | x O13 | linked_spawn.py | d72a3dda |
| Linked machines | Parent told of the end of an agent started there | Claude | F | F | F O12 | linked_spawn.py | d72a3dda |
| Linked machines | Parent told of the end of an agent started there | Codex | F | F | F O12 | linked_spawn.py | d72a3dda |
| Linked machines | Parent told of the end of an agent started there | Copilot | - | - | - | linked_spawn.py | d72a3dda |
| Linked machines | Parent told of the end of an agent started there | OpenCode | - | - | - | linked_spawn.py | 9460d267 |
| Linked machines | Parent told of the end of an agent started there | Pi | - | - | - | linked_spawn.py | 9460d267 |
| Linked machines | Parent told of the end of an agent started there | Antigravity | - | - | - | linked_spawn.py | d72a3dda |
| Linked machines | Parent told of the end of an agent started there | ACP | - | - | - | linked_spawn.py | d72a3dda |
| Native app | Chat, find, search, History | Claude | P | P | P | apps_native_chat.py | 9460d267 |
| Native app | Chat, find, search, History | Codex | P | P | P | apps_native_chat.py | 9460d267 |
| Native app | Chat, find, search, History | Copilot | P | P | P | apps_native_chat.py | 9460d267 |
| Native app | Chat, find, search, History | OpenCode | P | P | P | apps_native_chat.py | 9460d267 |
| Native app | Chat, find, search, History | Pi | P | P | P | apps_native_chat.py | 9460d267 |
| Native app | Chat, find, search, History | Antigravity | P | P | P | apps_native_chat.py | 9460d267 |
| Native app | Chat, find, search, History | ACP | P | P | P | apps_native_chat.py | 9460d267 |
| Native app | Write to an ended chat | Claude | x | P | P | apps_native_act.py | 9460d267 |
| Native app | Write to an ended chat | Codex | x | P | P | apps_native_act.py | 9460d267 |
| Native app | Write to an ended chat | Copilot | x | F | F O4 | apps_native_act.py | d72a3dda |
| Native app | Write to an ended chat | OpenCode | x (hub refuses) | x (hub refuses) | x (hub refuses) | apps_native_act.py | 9460d267 |
| Native app | Write to an ended chat | Pi | x (hub refuses) | x (hub refuses) | x (hub refuses) | apps_native_act.py | 9460d267 |
| Native app | Write to an ended chat | Antigravity | x | P | P | apps_native_act.py | 9460d267 |
| Native app | Write to an ended chat | ACP | x | P | P | apps_native_act.py | 9460d267 |
| Terminal app | Chat whole, window left open over a kill | Claude | P | P | F K1 | apps_tui_chat.py | d72a3dda |
| Terminal app | Chat whole, window left open over a kill | Codex | P | F | F K1 K6 | apps_tui_chat.py | d72a3dda |
| Terminal app | Chat whole, window left open over a kill | Copilot | P | P | P | apps_tui_chat.py | 9460d267 |
| Terminal app | Chat whole, window left open over a kill | OpenCode | P | - | F N1 | apps_tui_chat.py | 9460d267 |
| Terminal app | Chat whole, window left open over a kill | Pi | P | P | P | apps_tui_chat.py | 9460d267 |
| Terminal app | Chat whole, window left open over a kill | Antigravity | P | P | P | apps_tui_chat.py | 9460d267 |
| Terminal app | Chat whole, window left open over a kill | ACP | P | P | P | apps_tui_chat.py | 9460d267 |
| Terminal app | Search over chats | Claude | P | P | P | apps_tui_chat.py | d72a3dda |
| Terminal app | Search over chats | Codex | P | P | P | apps_tui_chat.py | d72a3dda |
| Terminal app | Search over chats | Copilot | P | P | P | apps_tui_chat.py | 9460d267 |
| Terminal app | Search over chats | OpenCode | P | - | - | apps_tui_chat.py | 9460d267 |
| Terminal app | Search over chats | Pi | P | P | P | apps_tui_chat.py | 9460d267 |
| Terminal app | Search over chats | Antigravity | P | P | P | apps_tui_chat.py | 9460d267 |
| Terminal app | Search over chats | ACP | P | P | P | apps_tui_chat.py | 9460d267 |
| Terminal app | Changes pane | Claude | P | - | - | apps_tui_act.py | 9460d267 |
| Terminal app | Changes pane | Codex | P | - | - | apps_tui_act.py | 9460d267 |
| Terminal app | Changes pane | Copilot | F | - | - O5 | apps_tui_act.py | d72a3dda |
| Terminal app | Changes pane | OpenCode | F | - | - O5 | apps_tui_act.py | 9460d267 |
| Terminal app | Changes pane | Pi | F | - | - O5 | apps_tui_act.py | d72a3dda |
| Terminal app | Changes pane | Antigravity | - | - | - | apps_tui_act.py | 9460d267 |
| Terminal app | Changes pane | ACP | F | - | - K5 | apps_tui_act.py | d72a3dda |
| Terminal app | S resumes a stopped chat | Claude | x | P | P | apps_wrong_resume.py | d72a3dda |
| Terminal app | S resumes a stopped chat | Codex | x | P | P wrong model O17 | apps_wrong_resume.py | d72a3dda |
| Terminal app | S resumes a stopped chat | Copilot | x | P | P wrong model O17 | apps_wrong_resume.py | d72a3dda |
| Terminal app | S resumes a stopped chat | OpenCode | x | F | F N2 | apps_wrong_resume.py | d72a3dda |
| Terminal app | S resumes a stopped chat | Pi | x | F | F N2 | apps_wrong_resume.py | d72a3dda |
| Terminal app | S resumes a stopped chat | Antigravity | x | P | P | apps_wrong_resume.py | d72a3dda |
| Terminal app | S resumes a stopped chat | ACP | x | P | P | apps_wrong_resume.py | d72a3dda |
| Terminal app | Write to an ended or paused chat | Claude | x | F | F O8 | apps_tui_act.py | 9460d267 |
| Terminal app | Write to an ended or paused chat | Codex | x | F | F O8 | apps_tui_act.py | 9460d267 |
| Terminal app | Write to an ended or paused chat | Copilot | x | F | F O8 | apps_tui_act.py | d72a3dda |
| Terminal app | Write to an ended or paused chat | OpenCode | x | F | F O8 | apps_tui_act.py | 9460d267 |
| Terminal app | Write to an ended or paused chat | Pi | x | F | F O8 | apps_tui_act.py | d72a3dda |
| Terminal app | Write to an ended or paused chat | Antigravity | x | F | F O8 | apps_tui_act.py | 9460d267 |
| Terminal app | Write to an ended or paused chat | ACP | x | F | F O8 | apps_tui_act.py | d72a3dda |
| Phone and browser | /m-next: chat from list, History and search hit | Claude | P | P | P | web_read.py | 9460d267 |
| Phone and browser | /m-next: chat from list, History and search hit | Codex | P | P | F K6 (raw output) | web_read.py | d72a3dda |
| Phone and browser | /m-next: chat from list, History and search hit | Copilot | P | P | P | web_read.py | d72a3dda |
| Phone and browser | /m-next: chat from list, History and search hit | OpenCode | P | P | P | web_read.py | 9460d267 |
| Phone and browser | /m-next: chat from list, History and search hit | Pi | P | P | P | web_read.py | 9460d267 |
| Phone and browser | /m-next: chat from list, History and search hit | Antigravity | P | P | P | web_read.py | 9460d267 |
| Phone and browser | /m-next: chat from list, History and search hit | ACP | P | P | P calls K5 | web_read.py | d72a3dda |
| Phone and browser | /m and /remote: chat | Claude | P | P | P | web_read.py | 9460d267 |
| Phone and browser | /m and /remote: chat | Codex | P | P | P | web_read.py | d72a3dda |
| Phone and browser | /m and /remote: chat | Copilot | P | P | P | web_read.py | d72a3dda |
| Phone and browser | /m and /remote: chat | OpenCode | P | P | P | web_read.py | 9460d267 |
| Phone and browser | /m and /remote: chat | Pi | P | P | P | web_read.py | 9460d267 |
| Phone and browser | /m and /remote: chat | Antigravity | P | P | P | web_read.py | 9460d267 |
| Phone and browser | /m and /remote: chat | ACP | P | P | P calls K5 | web_read.py | d72a3dda |
| Phone and browser | Page left open, engine killed in an answer | Claude | x | x | F K1 | web_live.py, web_misc.py down | 9460d267 |
| Phone and browser | Page left open, engine killed in an answer | Codex | x | x | F K1 | web_live.py, web_misc.py down | d72a3dda |
| Phone and browser | Page left open, engine killed in an answer | Copilot | x | x | P | web_live.py, web_misc.py down | d72a3dda |
| Phone and browser | Page left open, engine killed in an answer | OpenCode | x | x | F N6 | web_live.py, web_misc.py down | d72a3dda |
| Phone and browser | Page left open, engine killed in an answer | Pi | x | x | P | web_live.py, web_misc.py down | 9460d267 |
| Phone and browser | Page left open, engine killed in an answer | Antigravity | x | x | P | web_live.py, web_misc.py down | 9460d267 |
| Phone and browser | Page left open, engine killed in an answer | ACP | x | x | P | web_live.py, web_misc.py down | 9460d267 |
| Phone and browser | Write to an ended chat: /m-next | Claude | x | P | P | web_act.py resume | d72a3dda |
| Phone and browser | Write to an ended chat: /m-next | Codex | x | P | P | web_act.py resume | 9460d267 |
| Phone and browser | Write to an ended chat: /m-next | Copilot | x | P | P | web_act.py resume | d72a3dda |
| Phone and browser | Write to an ended chat: /m-next | OpenCode | x (page says so) | x (page says so) | x (page says so) | web_act.py resume | 9460d267 |
| Phone and browser | Write to an ended chat: /m-next | Pi | x (page says so) | x (page says so) | x (page says so) | web_act.py resume | 9460d267 |
| Phone and browser | Write to an ended chat: /m-next | Antigravity | x | P | P | web_act.py resume | 9460d267 |
| Phone and browser | Write to an ended chat: /m-next | ACP | x | P | P | web_act.py resume | 9460d267 |
| Phone and browser | Write to an ended chat: /m, /remote | Claude | x | F | F O8 | web_act.py resume | d72a3dda |
| Phone and browser | Write to an ended chat: /m, /remote | Codex | x | F | F O8 | web_act.py resume | 9460d267 |
| Phone and browser | Write to an ended chat: /m, /remote | Copilot | x | F | F O8 | web_act.py resume | d72a3dda |
| Phone and browser | Write to an ended chat: /m, /remote | OpenCode | x | x | x | web_act.py resume | 9460d267 |
| Phone and browser | Write to an ended chat: /m, /remote | Pi | x | x | x | web_act.py resume | 9460d267 |
| Phone and browser | Write to an ended chat: /m, /remote | Antigravity | x | F | F O8 | web_act.py resume | 9460d267 |
| Phone and browser | Write to an ended chat: /m, /remote | ACP | x | F | F O8 | web_act.py resume | 9460d267 |
| Phone and browser | Approve and deny on all three pages | Claude | P | x | P | web_misc.py approve | d72a3dda |
| Phone and browser | Approve and deny on all three pages | Codex | P | x | P | web_misc.py approve | d72a3dda |
| Phone and browser | Approve and deny on all three pages | Copilot | - | - | - | web_misc.py approve | 9460d267 |
| Phone and browser | Approve and deny on all three pages | OpenCode | P | x | P | web_misc.py approve | d72a3dda |
| Phone and browser | Approve and deny on all three pages | Pi | - | - | - | web_misc.py approve | 9460d267 |
| Phone and browser | Approve and deny on all three pages | Antigravity | - | - | - | web_misc.py approve | 9460d267 |
| Phone and browser | Approve and deny on all three pages | ACP | P | x | P | web_misc.py approve | d72a3dda |
| Phone and browser | Timeline plugin: chat | Claude | P | P | P live answer O19 | web_read.py | 9460d267 |
| Phone and browser | Timeline plugin: chat | Codex | P | P | P live answer O19 | web_read.py | d72a3dda |
| Phone and browser | Timeline plugin: chat | Copilot | P | P | P live answer O19 | web_read.py | d72a3dda |
| Phone and browser | Timeline plugin: chat | OpenCode | P | P | P live answer O19 | web_read.py | 9460d267 |
| Phone and browser | Timeline plugin: chat | Pi | P | P | P | web_read.py | 9460d267 |
| Phone and browser | Timeline plugin: chat | Antigravity | P | P | P | web_read.py | 9460d267 |
| Phone and browser | Timeline plugin: chat | ACP | P | P | P live answer O19 | web_read.py | d72a3dda |

## Every reader of a chat

Paths: engine rows are under `services/claudemon/src`, hub and CLI rows under `services/hub-rs/src/services` or `src`, apps under `apps/`.

| Surface | Reader | Where | Copilot, OpenCode, Pi, Antigravity, ACP | Claude, Codex |
|---|---|---|---|---|
| Engine | Read, page, live updates | daemon/api/conversation.rs:698, 970; streams.rs:13 | saved chat | live log while running, else own file |
| Engine | Find in a chat; search all chats | daemon/api/search/in_session.rs:100; search.rs:103 | saved chat | live log while running, else own file |
| Engine | Reactions | daemon/api/reactions.rs:22 | saved chat (marks in state.db) | live log while running, else own file |
| Engine | Handoff brief and transcript | daemon/api/handoff.rs:23 | saved chat | own file, whole |
| Engine | Checkpoints | session/checkpoints/mod.rs:712 | saved chat | live log only |
| Engine | Rows, History, first prompt, last reply | session/snapshot.rs; store/history.rs:180 | state.db, not the chat (O1) | state.db |
| Engine | Raw transcript | daemon/api/conversation.rs:27 | unsupported | Claude: own file always; Codex: unsupported |
| Engine | Subagent chat | daemon/api/conversation.rs:1136 | none, 404 (Antigravity: its own file) | own file always |
| Hub, Juno | Question to a thread | fleet/lookout/ask_fork.rs, transcript.rs | saved chat | Claude running: a fork of its own file; else live log while running, else own file |
| Hub, Juno | Catch-up, summaries, digest, recap | fleet/lookout/picture.rs:279, reading.rs, memory.rs | saved chat | live log while running, else own file |
| Hub, Juno | Fleet picture, briefing | fleet/lookout/mod.rs:2295 | rows and events, not the chat | same |
| Hub, MCP | get_conversation, read of @ mentions | mcp.rs:244; mcp/conversation.rs:3 | saved chat | live log while running, else own file |
| Hub, MCP | get_transcript | sessions/service/handlers.rs:1056 | saved chat | Claude: own file first, even while running; Codex: live log while running, else own file |
| Hub, MCP | respawn_with | mcp/respawn.rs:176 | saved chat | live log while running, else own file |
| Hub, MCP | list_resumable_sessions | sessions/discovery.rs | state.db | Claude: heads of its own files; Codex: state.db |
| Hub, MCP | workspacer mcp | cli/mcp.rs | saved chat | live log while running, else own file |
| Hub | Parent told of a child's end, result, notify_when | fleet/wakes.rs:1240; fleet/thresholds.rs:760 | saved chat | live log while running, else own file |
| Hub | Job output, "session finished" events | scheduling/jobs/follow.rs:174; jobs/events.rs:1003 | saved chat | live log while running, else own file |
| Hub | Automatic title, automatic Done | sessions/service/titles.rs:60; finishing.rs:150 | saved chat | live log while running, else own file |
| Hub | Handoff written by a model | sessions/live_controls/summary.rs | saved chat | live log while running, else own file |
| Hub | Moving a session, linked machines | topology/session_move/host.rs:318; federation | a brief made from the saved chat | a brief made from live log while running, else own file |
| Hub | Push "landed" | topology/push/watch.rs:475 | nothing (O10) | nothing |
| Hub | Fork | launch/agent_spawn.rs:371 | not offered | own file |
| Hub | Chats begun in a terminal | sessions/outside.rs; launch/continue_outside.rs | not offered | own files |
| CLI | logs, send --wait, run --wait, wait | cli/agents.rs, cli/watch.rs | saved chat | live log while running, else own file |
| CLI | claudemon watch | claudemon/src/tui/app.rs:151 | nothing | Claude: own file; Codex: nothing |
| Native app | Chat, earlier parts, find, search, boards, quotes | native/src/wire/backend.rs:576; ui/conversation/find.rs:405 | saved chat | live log while running, else own file |
| Native app | History list | native/src/sessions/requests.rs:511 | state.db | state.db |
| Native app | Changes per turn | native/src/ui/sessions/turn_changes.rs:188 | git records, not the chat | same |
| Terminal app | Chat, search, Changes pane | tui/src/claudemon.rs:131; app/input/query.rs:9; types.rs:1552 | saved chat | live log while running, else own file |
| Terminal app | Runs overlay | tui/src/runs.rs:164 | nothing | Claude: own files on this machine; Codex: nothing |
| Phone and browser | /m-next and /m: chat, search, handoff, changes | m-next/js/store.js; mobile.html:2292 | saved chat | live log while running, else own file |
| Phone and browser | /remote: chat | remote.html:904 (sessions.transcript) | saved chat | Claude: own file; Codex: live log while running, else own file |
| Phone and browser | Timeline plugin | plugins/examples/transcript-timeline/ui/index.html:285 | saved chat | live log while running, else own file |

## What still reads a provider's own file, and why

| What | Where | Why | After PR 3 |
|---|---|---|---|
| Claude and Codex, any stopped chat, and after a restart | daemon/api/conversation.rs:698; providers/codex_rollout.rs | Their chats are not saved yet | Goes with PR 3 |
| Claude: raw transcript; get_transcript, /remote, claudemon watch | daemon/api/conversation.rs:27; hub handlers.rs:1056 | The route returns the file itself, also while running | Should read the saved chat |
| Search and find for Claude and Codex | daemon/api/search.rs (locate, Prefilter) | Finds the file and reads it | Only for chats not imported |
| Handoff of Codex | daemon/api/conversation.rs:632 (whole_conversation) | The replay for reading is cut to its last part | Not needed |
| History copies | daemon/history.rs (copy_one) | Keeps a copy in case the provider deletes the file | Only as a source for the import |
| Subagent chats: Claude, Codex, Antigravity | daemon/api/conversation.rs:1136; providers/adapter.rs:264 | Child chats are saved nowhere | Needs a decision |
| Output of background tasks: Claude, Antigravity | daemon/api/tasks.rs:42 | The log exists only as the agent's own file | Needs a decision |
| Terminal app: Runs overlay | tui/src/runs.rs:164 | Reads Claude's subagent files directly, on this machine only | Needs a decision |
| Claude workflow cards | hub-rs/src/services/fleet/workflow_artifacts/ | Workflow state exists only beside Claude's file | Stays |
| Juno's question to a running Claude thread | claude_stream/ask.rs:264 | Runs claude --resume --fork-session | Stays: this is resuming |
| "Was this message recorded" for Claude | daemon/api/conversation.rs:834 | Asks what the CLI itself has written | Stays |
| Fork, resume, move to another account | daemon/spawn.rs:1369; session/account_move.rs | The agent continues its own conversation | Stays; the new saved chat needs the old part |
| Chats begun in a terminal; Claude's resumable list | hub sessions/outside.rs; sessions/discovery.rs; daemon/outside.rs | Workspacer never saw these chats | Import on continue; the list can use History |
| Is a session empty? | session/evidence.rs | Looks for a Claude file | Should also ask chats.db |
| Usage, cost, context | session/usage.rs, usage_report.rs; providers/*_usage.rs; hub services/usage/ | Counting | Stays |
| What the saved five missed while no engine ran | providers/copilot.rs (replay_history), pi.rs, opencode/taken.rs | Fills the saved chat, once | Stays: a kind of import |
| Copilot's plan | providers/copilot.rs:551 | The to-do list is only in Copilot's session.db | Stays |

## Not tested

- Real accounts and real models. Everything rests on real CLIs with a local fake model, or on stand-ins.
- The real Antigravity CLI: always a stand-in, so its own tools, subagents, titles and edits are open.
- Custom (ACP) agents other than OpenCode over ACP and stand-ins.
- OpenCode and Pi through the hub, which refuses to launch them. They were started through the engine.
- Linked machines over a real network. Two installs on one computer were used, and the apps' screens over a link were not tried.
- Codex plans, and Codex subagents on the web pages. Pi and Antigravity subagents.
- Turns cut off by a limit or a refusal on a real CLI.
- Reactions for Codex and Antigravity on the web pages; approvals for Copilot, Pi and Antigravity.
- A start of the engine beside a paused Copilot.
- The native app on macOS and Windows, and an import from a real Electron install.

## To repeat on PR 3, for Claude and Codex

- matrix.py claude, codex, codex stream, codex pty (with the files deleted)
- store.py midturn, upgrade and terminal for both
- agents_midreply.py, agents_tools.py, agents_away.py, agents_cli.py, agents_notify.py, agents_subagents.py codex
- handoff_cut.py, handoff_outside.py, handoff_delete.py, handoff_brief.py, handoff_plan.py, handoff_modes.py, handoff_upgrade.py
- juno_cursor.py, juno_self.py, juno_long.py, juno_files.py codex
- linked_reads.py, linked_extra.py
- apps_tui_chat.py, apps_native_chat.py, apps_wrong_resume.py, apps_embedded.py, apps_long.py
- web_read.py, web_live.py, web_act.py delete and resume, web_misc.py cut, down, scroll, kinds, terminal

# PR 3 checked

`claude/backup-pr3` at `49af306f` (#226, #227, #228 and main), 2027-01-01. "Old" is `7a3d614f`, main with #225 and without PR 3. Real debug builds of `workspacer serve`, `wks-shim`, `wks-tui` and `wks-native`; Claude Code 2.1.358, Codex 0.180.0, Copilot 1.0.129, OpenCode 1.19.6 and Pi 1.12.0 from npm in an empty home folder, against the fake model. No account, and never the signed-in `claude`. No app code was changed.

**In short:** the saved chat is the source for every reader and every provider: none was missed for the text of a main chat. Three defects had to be fixed before merging; at `4ef3b2c1` they are (see "Rerun for #229"). P1 is a page that stays wrong; P2 and P3 put wrong things into the saved chat for good.

## The author's claims

| Claim | Result |
|---|---|
| K1 to K4, K6 to K8, O2, O7, O21, O24, O25 and Codex's part of O6 are fixed or were right | Holds for K2, K4, K6, K7, O6, O7, O21, O24, O25. Holds with a rest for K1 (P2), K3 (P1), K8 (P10), O2 (P13) |
| `matrix.py codex`: 15 of 164 fail, all O1 | True. The same 15 in stream and pty. Claude: 0 of 164, and 0 in pty |
| `handoff_outside.py codex`: 4 of 47 fail, as Codex cannot resume such a fork | True: Codex itself says "missing source rollout". The chat still reads and hands off. What the user sees is poor: P12 |
| The list of what still reads provider files is complete | No, see below. What is missing in it is not the text of a main chat |

## What still reads a provider's file

Checked three ways: by reading the code; by deleting the files; and with `pr3_marked.py`, which changes the words in the provider's files and in our copies, then looks for the changed words in about 40 reads, running, restarted, stopped, and restarted again. Codex: none shows them. Claude: only a subagent's chat that nobody had opened before (that is its import) and the subagent's card.

Not in the author's list:

| What | Where | Chat content? |
|---|---|---|
| Workflow cards: start of the prompt and of the result | hub-rs fleet/workflow_artifacts/state.rs:203, 531, 609 | yes, 160 and 200 characters |
| Claude subagent cards: description, model, last tool and its input, not only status and tokens | claudemon session/claude_subagents.rs:762 | yes, short |
| Copilot's plan, from its session.db | claudemon providers/copilot.rs:551 | yes |
| Plan and open tasks of a resumed Claude, and of a Claude terminal | session/conversation/replay.rs:21; tail.rs | yes |
| The list of Claude's background commands, not only their output; gone after a restart without the file (old) | session/conversation/tail.rs:409, 520 | commands |
| Commands that Codex refused, added to a running chat | providers/codex/refusals.rs | yes, and saved |
| Antigravity: subagent cards and background tasks | providers/antigravity.rs:556; antigravity_artifacts.rs:378 | yes, short |
| OpenCode's message list after a restart | providers/opencode.rs:1303; opencode/taken.rs | a kind of import |
| The resume list opens the files of Workspacer's own sessions too; a name from History wins when there is one | hub-rs sessions/discovery.rs:53 | first words |
| "Was this message taken", "never used" | daemon/api/conversation.rs:564; session/evidence.rs | no, decisions |

The guard test `provider_files.rs` does not see SQLite files, `.meta.json` files, web pages or plugins.

## Scripts

Failed / checks. Every failure was looked at; "known" is a defect listed above that the author did not claim.

| Script | Claude | Codex | The failures |
|---|---|---|---|
| matrix.py | 0/164, pty 0/164 | 15/164, the same in stream and pty | O1 |
| matrix.py, Copilot, OpenCode, Pi, ACP real; Copilot, Pi, ACP, Antigravity stand-ins | 15/164 each | | O1, nothing new |
| store.py midturn, upgrade, terminal | 0 | 0 | |
| agents_midreply.py | 0/9 | 0/9 | |
| agents_subagents.py; agents_tools.py | 0/38; 1/317 for both | | a timeout of the ACP reader, not rerun |
| agents_away.py; agents_cli.py; agents_notify.py | -; 0/52; | 0/8; 2/52; 1/6 | the script expects "Chunk ID"; O1 |
| agents_apps.py titles, jobs, mentions, events | 8/137 for all | | titles, known |
| handoff_cut.py | 0/58 | 0/64 | |
| handoff_outside.py | 0/47 | 4/47 | see the claims |
| handoff_brief.py; handoff_modes.py | 0/79; 0/49 | 5/74; 3/43 | O1, known |
| handoff_plan.py | 2/32 | 20/32 | known; this Codex has no plan tool |
| handoff_resume.py; handoff_upgrade.py | 0/52; 0/14 | 0/52; 0/14 | |
| handoff_delete.py | - | 0/44 | |
| juno_cursor, threads, long, self, files, drift | 0 | 0 | |
| linked_reads.py; linked_handoff.py; linked_spawn.py | 3/196; 0/16; 0/28 for both | | O1 |
| linked_extra.py; linked_move.py; linked_juno.py | 5/12; 12/130; 4/18 for both | | O14, P13; the last one the same in old |
| web_read.py; web_live.py | 8/79; 4/27 | 20/79; 4/27 | O1, O19, reasoning never shown, known |
| web_misc.py cut, down, scroll | 0 | 0 | |
| web_act.py delete; resume; edits | 1/7; 6/10; 0/13 | 1/7; 6/10; 8/13 | O18, O8, O5 |
| web_long.py | 0/30 | 0/30 | |
| apps_native_chat.py; apps_native_act.py | 0/29; 0/13 for both | | |
| apps_embedded.py; apps_wrong_resume.py; apps_long.py; apps_unsaved.py | 0/15; 0/10; 0/6; 0/4 for all | | |
| apps_tui_chat.py, also with --direct | 0/20 for both | | |
| apps_tui_act.py | 2/12 | 2/10 | O8 |
| pr3_native_more.py; pr3_native_tasks.py | 0/12; 7/15 | 0/16; 0/15 | P19 (2); five checks that were too strict |
| pr3_native_rich.py | see note | 0/21 | |

Note: in pr3_native_rich.py claude, five checks failed at the time of writing. The screenshots show a whole chat: a click on a subagent's card opens its page instead of unfolding it, and after a search hit the window was scrolled up.

## Not tested

- Real accounts and models. The real Antigravity.
- Codex plans: this Codex offers the model no plan tool. Claude's plan mode.
- `/new` or `/resume` typed in Codex's own terminal; a rewind typed in Claude's terminal with /m-next open (by the code it hits P1).
- Linked machines on the phone page and in the apps. Codex across a link of old and new.
- The phone page with a picture uploaded from it. An import that fails as "could not be read" on that page.
- Updates with a turn in progress or with subagents. Chats of more than 5,000 items on this build in the engine.
- Notices (N3) in Claude and Codex chats. Boards and push. The idle stop on an unused fork.
- P15, and P14 but for slash commands, were read from the code, not run.
- Left to the other reviewers: lost or doubled messages, delete, rollback, speed. Seen in passing: a kill within about 0.3 s of a launch loses the first message, in old too (Codex).
- The native panel with background output was seen over the hub only. The terminal app's jump to a search hit in an imported chat. `claudemon watch` (read only). macOS and Windows.

## Findings, ranked

"New" fails here and not in old. Scripts are in this folder.

### Since then: the branch moved to `e1d7b2c`

`claude/backup-pr3` got 13 commits while this ran. All above is about `49af306f`; of the newer commit only this was run again (its own hub and engine, real Claude Code and Codex):

| | At `e1d7b2c` |
|---|---|
| P1 | Fixed: store.js compares the epoch. revert 0 of 5 checks fail, misses 0 of 12 kills |
| P2 | Still there, in stream; the picture and the escalation (`pr3_split_reply.py stream`) |
| P3 | Still there (`pr3_error_again.py claude clear stop`, `pr3_clear_twice.py claude`) |
| P7 | Still there (`pr3_unsaid_fork.py claude`, 5 of 8) |

**Also to look at in `e1d7b2c`** (read, not run): `until_read` in session/conversation/follow.rs:145 has `read().filter(|_| false)`, so it always returns at once and the wait before a terminal's chat is read (daemon/chat_import.rs:112, 144) never happens. Only the last commit, "Backup of uncommitted work", has it; it looks like a change made to see a test fail and left in.

### Rerun for #229 at `4ef3b2c1`

2027-01-01, `claude/ecstatic-babbage-n5vc1n` at `4ef3b2c115bc`. Real hub and engine (debug), real Claude Code 2.1.358 and Codex 0.180.0, the fake model, no account, WORKSPACER_USAGE_POLL_ON_BOOT=0. "Base" is `27cf9aa59`. Failed / checks.

**P1, P2, P3, P4, P6 and P7 are fixed. P8 is fixed but for a page reloaded on History (P20). Nothing new must be fixed before merging.**

| | Result | Run |
|---|---|---|
| P1 | Fixed | `pr3_web_open.py revert codex` 0/5; `misses codex` 0 of 12 kills, and 0 of 12 in a terminal (`misses codex pty`) |
| P2 | Fixed | `pr3_split_reply.py stream` 0/8, `pty` 0/4 |
| P3 | Fixed | `pr3_error_again.py claude clear stop` 0/4, with a kill before it 0/6, in a terminal 0/4; `pr3_clear_twice.py claude` 0/6 |
| P4 | Fixed | `pr3_clear.py stream` and `pty`: nothing missing after a cut, a stop, a resume or an import, and the agent remembers what came after /clear. New `pr3_after_clear.py`, fork and fork at a message before and after /clear, running, restarted, stopped: 0/51 in stream, 0/51 in a terminal. ask_fork after /clear: `pr3_ask.py claude plain` 1/35, and that one is P17 |
| P5 | Not run, its fix is elsewhere | |
| P6 | Fixed | `pr3_same_id.py codex` 0/4, `pty` 0/4 |
| P7 | Fixed | `pr3_unsaid_fork.py claude` 0/16, `codex` 0/16; `pr3_suspects.py emptyfork` goes on for both |
| P8 | Fixed in the engine and when History is opened from the list | `pr3_web_open.py import codex` 0/7. On a reload: P20 |
| P11 | Fixed | `pr3_first_after.py codex` 0/17, `claude` 0/13 |
| P12 | Fixed | `pr3_gone.py claude` 0/14, `codex` 3/20. Those three want an answer, which Codex cannot give; the chat now says "Codex no longer has this conversation. Hand it off to go on with it in a new session.", and the handoff works |
| P14 | Slash commands are in get_transcript | `pr3_suspects.py transcript`; the rest not run |

`until_read` has no `.filter(|_| false)` in this commit.

Seen on the way, neither needs to hold the merge:

- **P20. /m-next: the import row is missing when the page is loaded on History** (Claude and Codex; the row is new with this PR, so base has no such row)
  - Steps: have saved sessions, open History, reload the page. `pr3_import_row.py claude | codex`: there 0 of 10 times after a reload, 10 of 10 when opened from the list. "Refresh" brings it back.
  - Cause (read): m-next/js/views/history.js:220 asks once when the view opens; readImport (:99) returns when the bus is not connected yet, and nothing asks again.
- **P21. Codex: when its app-server does not start, the message a session was launched with is not sent** (old: the same in base, 3 of 3 in both)
  - Steps: a codex that refuses `app-server`, launch with a message. `pr3_fallback_first.py`. It also happened by itself once, with five rigs at a time on 4 cores.
  - What: the text stays in Codex's composer, and goes out joined to the next message. Another session started in that folder after it showed the first one's chat and not its own (1 of 3 in both builds).
  - The one page in `misses codex` that seemed short was this: the answer was there, above the joined message.

Not run at this commit: the native and terminal apps, linked machines, the matrix, the other providers, P9, P10, P13, P15 to P19 (P17 was seen again). Not checked: /clear with subagents or in a chat that was imported.

### Must fix before merging

**P1. /m-next, left open, keeps undone turns and can miss the end of an answer** (Codex; new)
- Steps, undone turn: 3 turns with the page open, take the third back (`sessions.revert`), send a fourth. The third stays above it, also after an engine restart. `pr3_web_open.py revert codex`, 2 of 2.
- Steps, missing end: kill the engine in a streamed answer, let the answer end, start it. 6 of 20 kills left 16 to 25 of 40 words out; a later turn or opening the chat again does not help, only a reload. `pr3_web_open.py misses codex`. Old: 0 of 12.
- Cause, proved: m-next/js/store.js:1382 starts over only when `seq` goes back. Saved logs keep `seq` and get a new `epoch`. With the page patched in the test browser to compare the epoch (`COV_EPOCH=1`) both pass: 0 of 5 checks and 0 of 12 kills fail. /m compares it already (mobile.html:2299). `app.bundle.js` needs building anew.

**P2. A Codex answer is cut in two for good when the engine is killed in it** (Codex; new: old healed when the session stopped)
- Steps: a turn with a call that only the rollout has (view_image of a missing file, a refused escalation, bad arguments), then a slow answer; `kill -9` in the answer, start. `pr3_split_reply.py stream | pty`. Every run with the picture or the escalation.
- What: the call lands in the middle of the answer. get_conversation lastMessage, `logs --last` and so reports to a parent have only the end. It stays so after a stop.
- Cause (read): session/conversation/follow.rs (catch_up) and file.rs (Joining) add what the chat lacks at its end, not at its place in the file.

**P3. Claude: a stop after /clear adds old items again at the end of the chat** (Claude; new)
- Steps: a turn that fails with an API error (or is interrupted), a turn, `/clear`, a turn, stop. `pr3_error_again.py claude clear stop`, 4 of 4; old is clean. `pr3_clear_twice.py claude`.
- What: the old "API Error" is the last thing in the chat, so also the "last reply"; "[Request interrupted by user]" comes back as a message of the user.
- Cause (read): the row still names the file from before /clear, which is read again, and an error has no id to be known by.

### Should be fixed soon

**P4. After Claude's /clear the chat and the agent disagree, and an import misses half** (Claude; old cause)
- Steps: 2 turns, `/clear`, a turn, stop, resume, ask. `pr3_clear.py stream | pty`.
- What: the agent knows what was cleared and nothing said since. Fork and ask_fork do the same, and a fork at a message after /clear gives 404. The chat now shows everything, so nobody sees it; in old the chat lacked the same part as the agent.
- An old session imported from its file lacks all that was said after /clear, without a word, and Claude deletes that file after 30 days.
- Cause: claude_stream/driver.rs:412-429 resumes the row's id; the CLI goes on in a file with a new id, which is not recorded.

**P5. A chat that cannot be read looks empty** (Claude, Codex; N4)
- Steps: make chats.db one of a later version, start, open a stopped chat. `pr3_suspects.py unreadable`.
- What: only sessions.conversation, get_conversation and `logs` say why. sessions.transcript and get_transcript say `[]`, find and search 0 hits, handoff "no conversation recorded". In old these two providers still read from their files. Fork is refused, with the reason.
- Where: daemon/api/conversation.rs:21-40; search/in_session.rs:120; handoff.rs:29.

**P6. Codex: calls of a model that counts `call_0` anew each turn are missing while it runs** (Codex; new)
- Steps: `pr3_same_id.py codex`, 4 of 4; old has all. Back after an engine restart or a stop. Real OpenAI ids are unique, so this is for local models.
- Cause: providers/codex/tui.rs:362-369 asks `has_call` of the whole chat, not of the turn.

**P7. A Claude fork in which nothing was said can never be used again** (Claude; old)
- Steps: fork, send nothing, close or stop, resume. `pr3_unsaid_fork.py claude`; `pr3_suspects.py emptyfork`.
- What: gone from the lists; a message gives "No conversation found with session ID". The saved chat is whole. Codex is fine.
- Cause: the CLI never wrote that fork; daemon/outside.rs (copy_again_if_unwritten) makes up for it only for outside conversations.

**P8. Session history says nothing about Codex chats still to be saved or without a file** (Codex; new)
- Steps: only old Codex sessions, open History on /m-next. `pr3_web_open.py import codex`, 2 of 2. No row and no retry; those without a file are all called "project".
- Cause: daemon/chat_import.rs (status, files_of) needs a first prompt or a count, which a Codex row lacks (O1).

### Later

- **P9. A Codex terminal started with a message: a call only the file has moves to the end of the chat after a restart** (new, 4 of 4). providers/codex/prompt.rs:636.
- **P10. A Codex terminal whose first turn takes under 0.5 s stays on "responding"** (rest of K8, old). `pr3_terminal_row.py 5`; prompt.rs:653.
- **P11. Codex: a fork from the first message after a restart or resume is refused** with "nothing comes before that message" (old). `pr3_first_after.py codex`; codex/turns.rs:266.
- **P12. Codex: a forked or undone chat whose files are gone says "thread not found" to every message** while the session looks ready. `pr3_gone.py codex`. It should say that the chat can be handed off.
- **P13. Codex: a place kept within about 0.4 s of a kill can later skip a message** (rest of O2). `pr3_cursor.py codex`, 3 of 3 when killed at once. Also an agent's own sinceSeq from before the update, both providers (`pr3_update.py`).
- **P14. get_transcript and /remote leave out slash commands, notices, errors, plans and decisions** (new for Claude in part). Slash command: `pr3_suspects.py transcript`; the rest read: daemon/api/conversation.rs:42-96.
- **P15. Read only:** Antigravity's subagent cards go when its folder is gone (antigravity_artifacts.rs:384); Copilot's plan is looked for in ~/.copilot also with a profile of its own home (copilot.rs:551); a subagent's chat gives its newest 2,000 items without a mark (conversation.rs:823).
- **P16. A session whose file was gone before it was ever imported** reads "No messages yet" instead of saying so. `pr3_suspects.py gone`.
- **P17. ask_fork to a running Claude thread is refused when its file is gone**, or just after an outside chat was continued (old). `pr3_ask.py claude plain | outside`.
- **P18. Small:** an imported Claude chat shows "[Request interrupted by user]" as the user's message; a Codex subagent reads "complete" while it works (old); a Claude terminal interrupted from outside stays on "responding" and never gets the next message (old, `pr3_pty_interrupt.py`).
- **P19. The native app shows a finished background subagent of Claude as working** until the app is restarted (old, every run). `pr3_native_stale_card.py nokill`. Likely cause: the engine lowers `startedAt` by some ms (session/claude_subagents.rs:72, 625) and the app then takes each update for an older run (native/src/wire/dto/session.rs, older_run).
- Still there and not claimed: O1, O5 (Codex), O8, O14, O15, O16, O18, O19.
