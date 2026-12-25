# Facts: running agents and talking to them
Checked in code, tree `scratchpad/combined` (main 222b13a + #68..#72), 2026-12-25. Nothing was run; this is a source read.
`[#NN]` = not on main yet. No tag = already on main. "Unreleased" = on main but after 0.171.0.
Path shorthands: N=`apps/native/src`, H=`services/hub-rs/src/services`, M=`services/hub-rs/assets/web/m-next/js`, K=`crates/workspacer-kernel/src`, C=`services/claudemon/src`.

## 1. Providers
- Native New Agent starts three built-ins, in this order and with these names: "Claude", "Codex", "Antigravity". N/launch/mod.rs:19, K/provider.rs:45
- Plus any agent you list under `acp.agents` in the hub's `config.yaml` (any CLI that speaks the Agent Client Protocol over stdio), shown under the name you give it. N/ui/launch/model_menu.rs:240, docs/acp-agents.md
  - Config file only, no form for it. Fields: `id`, `name`, `command`, `args`, `env`. Starts on this hub right away, cannot be queued or sent to another machine. Always starts in "Ask to approve". N/shell/navigation.rs:281
  - Gets Workspacer's tools only if the agent accepts HTTP MCP servers. docs/acp-agents.md
  - Docs use Gemini CLI as the example. Say "any ACP agent"; do not list tested agents, no test evidence was found for specific ones.
- GitHub Copilot: child only. An agent can spawn it; native New Agent and the phone do not offer it. H/launch/spawn_plan.rs:269. UI label "Copilot" (native), "GitHub Copilot" (phone).
  - Copilot has no approval prompts at all; its modes are effectively workspace-only or full access. docs/multi-agent-providers.md (Copilot section)
- OpenCode: refused everywhere. "the adapter does not work with current OpenCode versions". H/launch/spawn_plan.rs:266 [#68]. On main it still spawns. DO NOT list it.
- Pi: refused, "Pi has no MCP bridge". H/launch/spawn_plan.rs:261
- /m-next New agent offers two only: "Claude" and "Codex". M/views/newagent.js:11-14. No Antigravity, no ACP there. It can still open, answer and resume those sessions. M/store.js:341
- Safe count line: "Start Claude Code, Codex or Antigravity. Add any ACP agent. Agents can also call GitHub Copilot."
- It runs the CLIs you installed, signed in with your own accounts. Claude and Codex sessions start headless ("stream") by default. H/launch/spawn_plan.rs:425

## 2. Starting an agent (native New Agent)
- Page title "New session"; button "Start session" (or "Continue" when resuming, "Queue session" when queued). N/ui/launch/mod.rs:557, 933, 931
- Pick a folder, type the first message, choose model. The message is optional. Ctrl/Cmd+N opens it. N/ui.rs:550
- One menu for model, thinking level and access, with a rail ("Favorites", then each harness) and "Search models…" across all of them; Ctrl/Cmd+1 to 9 picks a favorite. N/ui/launch/model_menu.rs:48, 189, 870 (unreleased)
- "Isolated worktree" switch for git projects: "The agent works on a branch of its own in a separate folder"; remembered per project. N/ui/launch/worktree.rs:70, 100
- "Run on": "This machine", each linked machine, or "Best fit"; "Queue if busy" on this machine. N/ui/launch/mod.rs:1764, 1836; N/topology/hosts.rs:1098
- "Account": shown when you have two or more Claude accounts (launch profiles), for that session only. Claude only. N/ui/launch/account.rs:1, 72 [#68]
- You can also start one from the command line with no window: `workspacer run "…"`. docs/background-agents-cli.md [#71]
- Sessions name themselves (automatic titles, on by default). services/hub-rs/assets/config-defaults.json:210

## 3. Access modes (exact labels, same words on desktop and phone)
- "Ask to approve": "The agent asks when a tool needs approval." This is the default. N/launch/mod.rs:71-97; M/actions.js:259
- "Accept edits": "Allow file edits; other tools may still need approval."
- "Auto": "Approve edits and safe commands; ask before irreversible actions." Passed to the provider as its own `auto` mode; the provider decides what is safe, not Workspacer. N/launch/mod.rs:95, 130
- "Plan mode": "Explore and plan before making changes."
- "Full access": "Run tools without approval prompts."
- Claude, Antigravity and ACP agents get all five. Codex gets "Ask to approve" and "Full access" (plus a separate plan mode when its CLI offers one). N/launch/mod.rs:71
- A running session's access can be changed live; the provider may refuse (Claude full access when it was launched with approvals on). apps/native/README.md "Model and effort"

## 4. Approvals, questions, plans
- They are cards at the end of the chat, in place, not a modal; scrolled away, a "Waiting on you · Permission · Bash" pill leads back. N/ui/conversation/decisions.rs:565, 614 (unreleased)
- Permission card heading "Permission needed · {tool}". Buttons: "Allow once", then one button per grant the agent offers in its own words (e.g. "Always allow Bash(npm test:*) this session"), "Deny", "Deny with note…". N/ui/conversation/mod.rs:754, 826, 838, 863, 881
  - The note goes to the agent so it can change course (Claude reads it as the deny reason; Codex as a message). mod.rs:870
- Plan card: "Plan ready · review it before Claude starts"; "Approve plan" and "Keep planning…". The plan renders as a document. mod.rs:930, 960, 970
- Question card: "Needs your input · N questions"; pick options or type; "Send answer" / "Send answers". N/ui/sessions/questions.rs:475, 638
- Questions that do not block (Codex): "The agent keeps working; answer whenever you like." N/ui/sessions/async_questions.rs:360
- MCP servers that ask you for information show who asks, and nothing is sent until you submit. N/ui/sessions/questions.rs:473, 673
- A decision is tied to the card you saw. If the request changed meanwhile, the hub refuses it instead of approving something you did not read. apps/native/README.md "Decisions are bound to the card you saw". The same rule for agents that approve for others [#68]
- Ctrl/Cmd+J (or `g n`) jumps to the next session waiting on you; `y` allows once, `x` denies, when nothing is being typed. N/ui.rs:632-636 [#68]
- After deciding, the card stays as a receipt of what was decided. (unreleased)
- Phone: same words, "Allow once", "Deny", "Approve plan", "Keep planning", session grants. M/views/chat.js:566-576

## 5. Agents that start agents: the spawn-agent skill
- Workspacer hands ordinary agents a skill called `spawn-agent` at launch (Claude calls it `workspacer:spawn-agent`). Nothing is written into your repo. .rivet/context/domains/agent-spawn.md "Per-session agent skills"
- File: `services/hub-rs/assets/skills/spawn-agent/SKILL.md`, 53 lines in this tree. Quotable, verbatim (join wrapped lines):
  - "Give the child one self-contained first message: objective, acceptance criteria, verified files or findings, constraints, expected checks, and a concise delivery summary."
  - "Use `worktree:true` for code changes that need isolation; use the current checkout for read-only work or when the user explicitly wants shared edits."
  - "Honor an explicit provider or model choice."
  - "After spawning, end your turn. Do not poll. Workspacer sends you the child's progress, blocker/escalation, completion, and missed-wake catch-up events."
  - "Reply with `send_message` when the child needs direction, and validate its reported outcome before presenting it as complete."
  - DO NOT quote its provider list: it still names `opencode`, which the hub now refuses.
- Tool: `spawn_agent`. Main parameters: `provider`, `model` + `exactModel`, `effort`, `cwd`, `message`, `label`, `worktree`, `skipPermissions`, `acpAgent`, `hub` (run it on a linked machine), `resultSchema` (validated machine-readable result). services/hub-rs/assets/mcp-tools.json
- A child is a full session: nested under its parent in the sidebar, you can open it, message it, approve for it. K/sidebar/list.rs:262
- Wakes: the parent is told when a child finishes, about 1.5 s after it settles, or when it has been blocked on you for 20 s, or when it reports progress. H/fleet/wakes.rs:258-285
  - Also told when a child finishes with the same words as last time, or is stopped while waiting. [#68]
- `worktree:true` from an agent falls back to the checkout with a note if the folder is not a git repo. mcp-tools.json `worktree`
- A child asks for approval like any other unless you turn on "Child sessions start with full access" (off by default). N/ui/shell/settings.rs:1545; H/launch/spawn_plan.rs:390
- No limit on nesting depth or number of children was found in the spawn path. Do not claim a limit, and do not claim "unlimited" as a feature.
- Ordinary agents use `trackTask:false`; the tracked task and workflow machinery belongs to the retired Fleet Manager. Nothing starts a Fleet Manager any more. settings.rs:1569. Leave it out of the copy.
- Claude and Codex's own built-in subagents are shown too, as read-only rows ("Read-only subagent"). N/ui/sessions/children.rs:799
- Other built-in skills: project-brief, scheduled-jobs, response cards. services/hub-rs/assets/skills/plugins.json

## 6. Moving work between providers
- "Continue with Codex…" / "Continue with Claude…": starts the other agent in the same folder with a written brief. Works from Claude, Codex and Antigravity (Antigravity continues with Claude; you cannot hand off TO Antigravity). N/launch/handoff.rs:62-81; N/ui/conversation/mod.rs:1041
- Three ways to write the brief: "Written by {agent}" (one turn, up to 2½ minutes), "Summary by a fast model", "Quick summary" (instant, no model). N/ui/launch/handoff.rs:549, 563, 574
- The brief names a transcript file holding every message Workspacer kept, so the next agent can look up what the brief shortens. (unreleased)
- Switch inside one conversation: in a running session's model menu pick a model on the other provider. "This conversation continues with {other} in the same folder. It starts from a summary of everything so far, which stays above a divider. The {old} agent is ended." One sidebar row, divider "Switched to …". N/ui/launch/model_menu.rs:1126 (unreleased)
- It carries a brief, not the provider's own memory. Say "carries on from a summary", never "same context".
- Access never widens on a handoff. N/launch/handoff.rs:120
- "Start fresh from a summary": same provider, empty context. N/ui/launch/handoff.rs:161. Also on the phone. M/views/island.js:266

## 7. Usage limits, cost, context
- When the 5-hour or weekly window is spent: "{provider}'s 5-hour usage limit is reached · resets in …", with "Continue with Codex…" and "Wait for the reset". N/ui/conversation/mod.rs:1041-1077
- Sidebar "Usage": one line per connected account, percentages, reset countdowns, a tick for even pace. N/ui/usage/mod.rs:1
- Context meter in the composer; amber from 70%, red from 90%; "Compact now" at 90%. apps/native/README.md "Chat polish"
- Cost is an estimate. GPT-5.x and GPT-6 show no cost (prices unconfirmed). CHANGELOG [#68]. Do not promise cost for every provider.
- Resuming a session with a cold prompt cache warns what the next message re-sends and offers a fresh start from a summary. M/views/chat.js:441

## 8. Pausing, resuming, staying alive
- A quiet Claude or Codex session is paused after 30 minutes to save memory: its process stops, the row reads "Paused", and your next message resumes the same conversation. H/sessions/mod.rs:441; C/session/store/lifecycle.rs:850. `0` turns it off (`sessions.idleShutdownMinutes`).
  - Really works only with [#68]: main skips every session started through the app (`engines.bound` check; #68 adds `pausable`).
  - Never pauses one that is mid-turn, waiting on you, running a background task or subagent, or that scheduled its own wake. lifecycle.rs:850, 970
  - Server mode uses 5 minutes. H/topology/idle_host.rs:106
- Resume works for Claude, Codex, Antigravity and ACP agents. Not Copilot. K/provider.rs:65
- Agents keep running while Workspacer updates or restarts, and survive a crash of the app: each runs under a small `wks-shim` process. C/agent_shim.rs:1-30 (0.171.0)
- Quitting stops your agents by default. Closing the window quits unless you turn on "Keep running when closed". N/shell/navigation.rs:193. A headless hub keeps them. [CLI: #71]
- Signed out of Claude: the reply comes with a "Sign in" button; "Sign in, then send your message again." N/ui/fleet/fleet_card.rs:677, 707 [#68]
- Failed requests say so: "Overloaded · retry 3 of 10" (Claude). N/ui/conversation/mod.rs:1510 [#68]

## 9. The sidebar
- One list on desktop and phone: same sections, order, nesting, names, words, menu. K/sidebar/, M/sidebar.js:1 [#72]. On main the two are separate implementations.
- Two views, "Status" (default) and "Triage". N/shell/navigation.rs:50; Settings → General → "Sidebar view". The choice is shared by every device on the hub [#72].
- Status view sections: "NEEDS YOU", "WORKING", "INACTIVE". K/sidebar/list.rs:175-208
- Triage view: Juno's row on top, then "PINNED", "NEEDS YOU", "WORKING", "IDLE", "LATER", "DONE", in that order. Later and Done start folded. K/sidebar/list.rs:349
- Row words: "Needs approval", "Needs your input", "Working", "Agents working", "Background task", "Background", "Starting", "Finished", "Idle", "Paused", "Ended", "Couldn't start", "Offline", "Unreachable". K/sidebar/status.rs:64-122; K/sidebar/mod.rs:290
  - "Finished" = it ended a turn nobody has opened yet, so it stays under NEEDS YOU until you look.
- Menu: "Pin", "Do later · in 1 hour / this evening / tomorrow / next week / until I bring it back", "Mark done", "Bring back", "Archive". K/sidebar/menu.rs:113-138
- Something set aside comes back at its time, or early if it needs an approval or answer. docs/triage-view-and-lookout.md "Resurfacing rules"
- A child stays under its parent, and a parent moves up when any child needs you. list.rs:236

## 10. Juno, the assistant
- One session per hub that watches all your other sessions, so you can ask what is going on. Default name "Juno", you can rename it (24 characters). H/fleet/lookout/mod.rs:1; H/shell/config.rs:332. "Lookout" is the internal role name; use "Juno" in copy.
- Where: its row at the top of the Triage view. It is NOT in the default Status view. N/ui/sessions/lookout.rs:1-6
- Runs on Claude unless you choose another ("Assistant provider"). Pi and OpenCode are refused. H/fleet/lookout/mod.rs:2690-2705
- On the phone: chat with it (main); start it there, "Off — tap to start" [#72]. M/store.js:839
- What it can do (services/hub-rs/assets/lookout-doctrine.md):
  - Say what finished, what is stuck and what needs you, from live state, starting with what happened since you last looked.
  - Start sessions, pick up an old thread, message another agent, when you ask.
  - Tell you when a session is done: `notify_when` on "finished", "blocked", "ended". H/fleet/thresholds.rs:305 [#68]
  - Ask a busy Claude session a question without interrupting it, through a read-only copy that is thrown away. For other sessions a model reads the stored transcript instead. H/fleet/lookout/ask_fork.rs:1; C/providers/claude_stream/ask.rs:1 (unreleased)
  - Tidy the sidebar when told to; the row then says "Moved by Juno: why". K/sidebar/triage.rs:92
  - Save your repeated requests as skills that every new session loads, in every provider. H/fleet/lookout/skills.rs:5; up to 100. H/launch/user_skills.rs:35 (unreleased)
  - Write jobs. On-demand ones run at once; a schedule waits for your approval. At most 20. H/scheduling/jobs.rs:66 (unreleased)
  - Remember preferences, decisions and promises as notes across fresh conversations. Fresh conversation after 8 idle hours by default. config-defaults.json `freshAfterIdleHours`
- Reactions, in Juno's chat only: you can use 👍 ❤️ 😄 🎉 🤔 👎; Juno can thumbs-up yours instead of replying. A reaction never answers a question or approves anything. K/reactions.rs:7 (unreleased)
- Limits to be honest about:
  - Juno and the agents Juno starts run with FULL ACCESS by default (`agents.lookout.fullAccess`). H/shell/config.rs:425 (unreleased). If the page mentions Juno and approvals together, it must say this.
  - It is told never to approve for you unless you ask. That is an instruction, not a lock.
  - The hub writes short running summaries with a small model (Haiku by default), up to 60 an hour, whether or not Juno is open; it uses your subscription and can be turned off. H/fleet/lookout/mod.rs:6; guards.rs:9
  - One per hub. It does not edit code unless asked.
- A phone paired with "Triage" access cannot message Juno unless you allow it. CHANGELOG [#70]

## 11. The chat
- Type while the agent works and it steers: "Sent · the agent reads it at its next step". N/ui/conversation/transcript.rs:1952
- "Queue" (Tab) holds it until the turn ends; the queue can be reordered, edited and paused, "Sends one per turn, in order"; it belongs to the hub, so every device sees one queue. "Send now" has the agent read it right away. N/ui/conversation/mod.rs:1249, 1267; N/ui/sessions/message_queue.rs:365
- Simplified chat, on by default: a turn's tool calls and thinking fold into one line, "Worked for 4 min"; click to open. N/ui/conversation/work.rs:581 (unreleased)
- Rail at the left edge with a mark for every message you sent; hover to preview, click to jump, drag to scrub. N/ui/conversation/turn_rail.rs:1 (unreleased). The phone has a pill that steps between your messages.
- "Tasks n/m done", the agent's own plan pinned under the title. N/ui/conversation/plan.rs:156
- `/` lists the agent's commands and skills; `#` finds pull requests and tickets. N/ui/sessions/slash.rs:1; references.rs:600
- Attach images and PDFs up to 8 MiB, or paste a screenshot. N/ui/sessions/attachments.rs:96. Up to 8 images per message reach Claude and Codex as images. N/sessions/attachments.rs:13. The phone sends photos and screenshots only. M/views/chat.js:55, 240
- File paths, `file:line` and commit hashes in replies are links. N/conversation/links.rs:1
- Background tasks (dev servers, async agents) have a live log and a Stop button. N/ui/sessions/background_tasks.rs:1
- Search: Ctrl/Cmd+K finds sessions, commands, settings [#68], and what was said in any session (2+ characters). N/ui/shell/palette.rs:555; N/sessions/search.rs:1. History itself filters by name, project, folder, provider, model.
- Model, thinking level and access change mid-session; the chat marks where. (unreleased divider)
- "Fork from here" / "Fork session": a new session with the conversation up to that point. N/ui/sessions/session_tools.rs:348, 859

## 12. Undo for file changes
- Each turn that changed files in a git repo is snapshotted at its start and end, for every provider. Card: "N files changed +a −d" with the diff. C/session/checkpoints/mod.rs; N/ui/sessions/turn_changes.rs:1 (0.171.0)
- The button depends on the provider: Claude "Rewind files to here"; Codex "Undo from here" (drops that message and later turns from the conversation; it is NOT a file restore); others "Restore files to before this turn", with preview and "Undo restore". turn_changes.rs:10, 669, 901; session_tools.rs:680-689
  - So in the app a Codex session has NO file restore; it only shows the diff. The phone has no restore either.
  - Safe copy: "See what each turn changed. On Claude, put the files back." Never "undo any agent's edits".
- Your branch, index and stash are not touched. Ignored files and submodules are not covered; needs git.
- Kept: 50 turns per session, 500 per repository, 30 days, and always the newest 10 of a session in use. config-defaults.json:293; checkpoints/mod.rs:119-125 (the 500/30/10 bounds are unreleased)

## 13. Numbers that hold up
- 3 built-in agents to start + any ACP agent + Copilot as a child.
- 5 access modes. 8 built-in themes plus an editor for your own. N/shell/appearance.rs:57
- 6 reactions. 100 skills. 20 Juno jobs. 8 images a message.
- 2,000 rows and 4 MiB of text per open chat in memory. N/conversation/transcript.rs:10-11
- Screen updates while streaming: 20 a second (50 ms), NOT 30. N/controller.rs:105. The native README's "approximately 30" is stale.
- 30 minutes to pause, 500 turns / 30 days of undo.
- 118 tools in the operator MCP list, 18 for triage, 10 for view (mcp-tools.json). Includes legacy Fleet and pane tools and `react`/Juno-only ones; do not advertise 118.

## 14. What it does not do (this area)
- No voice or dictation (no code for it).
- No OpenCode, no Pi. Copilot cannot be started by you, only by an agent.
- The phone starts Claude and Codex only, and cannot send PDFs.
- Providers are not equal: Codex has two access modes and no file restore in the app; Copilot has no approvals and cannot be resumed; asking a live copy works for Claude only; hand-off targets are Claude and Codex.
- Handing over passes a summary, not the full context.
- Quitting stops agents unless you keep it running or use a headless hub.
- Worktrees separate files and branches, not machines: no sandbox.
- Math and Mermaid in documents show as source.
- Juno is hidden until you switch the sidebar to Triage.
- Every CLI needs its own install and sign-in.

## Docs found stale (do not copy from)
- docs/features.md: "18 built-in themes", pane rows and `/m` rows describe the deleted Electron app; says Juno is started from native only (wrong after #72).
- .rivet/context/domains/cross-provider-handoff.md still lists OpenCode; `spawn_agent`/`list_providers` help text still lists OpenCode; SKILL.md lists `opencode`.

## Top 10 things worth saying on a home page
1. Claude Code, Codex, Antigravity and any ACP agent in one native window, on your own accounts.
2. Any agent can start another on a different provider, in its own worktree, and is woken when the child finishes or gets stuck.
3. The list sorts itself by who needs you, and it is the same list on your phone. [#72]
4. Approve, deny with a note, approve a plan or answer a question inside the chat; Ctrl/Cmd+J takes you to the next one waiting. [#68 for the key]
5. Ask Juno what finished, what is stuck and what needs you. Have it start work and tell you when it is done. [#68 for telling you]
6. Out of Claude usage? Carry on with Codex in the same folder, from a written brief, and back.
7. See exactly which files each turn changed, with the diff. Claude sessions can put them back (Codex cannot).
8. Type while it works: steer now, queue for later, or make it read at once.
9. Updating the app does not stop your agents, and idle ones pause to free memory and pick up on your next message. [#68 for pausing]
10. Set work aside until tonight or tomorrow; it comes back sooner if it needs you.

## Things the old page says that are now false (this area)
- "Claude Code and Codex" / "choose Claude or Codex": Antigravity and configured ACP agents also start from New Agent.
- "4 agent CLIs", and OpenCode "as a child": OpenCode is refused [#68].
- "work{spacer} drives Claude Code, Codex, OpenCode and GitHub Copilot": same.
- "OpenCode and Copilot only arrive as spawned children": only Copilot does now.
- "Screen updates are capped near 30 a second": it is 20.
- "Child agents start with full access": the setting is "Child sessions start with full access".
- "spawn-agent is thirty lines of markdown": 53 lines.
- "There is no daemon … no helper to keep in step", "one process": each agent runs under a small `wks-shim` helper shipped beside the app.
- "Quit, and everything it started is shut down with it": still the default for Quit, but not for updates or crashes, where agents keep running.
- "the native app does less … no Fleet Manager": true, but it now omits Juno, which watches every session.
- Button "Start" in New Agent is "Start session".
- Seen in passing, other areas: no Intel Mac build and "install the new download yourself" on macOS/Linux are both out of date since 0.171.0.
