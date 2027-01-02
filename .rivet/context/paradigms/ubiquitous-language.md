---
title: Ubiquitous language (glossary)
tags: [glossary, naming, ddd, domain-model, kernel]
related_paths:
  - "docs/architecture/domain-model.md"
  - "crates/workspacer-kernel/src/lib.rs"
  - "crates/workspacer-kernel/src/ids.rs"
  - "crates/workspacer-kernel/src/project.rs"
  - "crates/workspacer-kernel/src/provider.rs"
  - "crates/workspacer-kernel/src/session.rs"
  - "crates/workspacer-kernel/src/transport.rs"
  - "services/hub-rs/assets/hub-vocabulary.json"
owner: Damien Touchette
last_reviewed: 2026-12-01
---

# Ubiquitous language

One name per concept, used the same way in code, bus methods, docs, UI copy
and conversation. This is §2 of `docs/architecture/domain-model.md`; the plan
there explains the bounded contexts and the rename roadmap. The shared types
for the core terms (`SessionId` and the other ids, `ProjectPath`, `Provider`,
`Transport`, `SessionMode`, `SessionStatus`, the bus method consts) live in
`crates/workspacer-kernel`.

Rule: the **canonical term** is the only one used in new code, docs and
review. Terms in the *avoid* column get renamed when touched, or in the
dedicated rename PRs listed in §7 of the plan.

### Core

| Canonical term | Meaning | Avoid / migrate from |
|---|---|---|
| **Session** | One conversation run by one Provider CLI, identified by a `SessionId`. The entity everything hangs off. **The word in code, bus and UI** ("New session", "Child sessions", "End session"). | `agent` as a noun for the entity, `thread` (Codex's name, keep only in the Codex adapter), `rollout` (Codex's on-disk log) |
| **Agent** | The AI doing the work *inside* a Session. Only where the actor is meant: "the agent is responding", "Send to agent". Never for the row, the list or an identifier. | `agentId` meaning a session id; "New agent", "Child agents", "stopped agents" in UI copy |
| **Provider** | The agent family: `claude`, `codex`, `copilot`, `antigravity`, `pi`, `opencode`. One `Provider` enum, shared. | `backend`, `harness`, `engine`, `adapter` used for this; free strings `"claude"` |
| **Provider CLI** | The installed executable for a Provider, with its resolution, install and update. | `harness`, `harness binary`. The config key `agents.binaries` stays as is. |
| **Transport** | How the engine drives a Provider CLI: `Pty`, `Stream` (structured stdout), `Rpc` (Codex app-server). Codex "hybrid" becomes an explicit variant. | `managed` as a separate axis (it is a transport property) |
| **Session Engine** | claudemon: owns Sessions, transports and conversation capture. The only thing called an "engine". | `daemon` in client code; `LaunchEngine`, `keep_warm::Engine` (rename those) |
| **Hub** | The control plane: routes Capabilities, runs services, publishes Events. | `brain` (retired) |
| **Backend** | Hub plus Session Engine in one process (`workspacer_hub::backend::Backend`). In native, the **Embedded Backend** when `--local`. | `host` for this (native `host.rs`) |
| **Capability** | A bus method (`namespace.verb`) owned by exactly one Bounded Context. | |
| **Event** | A published fact (`namespace.pastTense`, e.g. `projectLinks.changed`). | snake_case `agent.state_changed` (later `sessions.stateChanged`, retired for `sessions.snapshot`); singular/plural mismatch with methods |
| **Snapshot** | The Hub's published, client-facing projection of a Session. A wire type, not the engine's internal state. In hub-rs a stored row is read through `sessions::row::SessionRow`, never `row["…"]`. | |

### Session lifecycle and interaction

| Canonical term | Meaning | Avoid |
|---|---|---|
| **Session mode** | What a Session is doing, as the engine reports it (`mode`): `unknown` (no hook yet), `input` (Idle, at the prompt), `responding`, `approval` (awaiting an Approval), `question` (awaiting an answer), `stopped`. Kernel `SessionMode`. The fine state clients render. | `state: String` |
| **Session status** | The Hub's coarse lifecycle stamp beside the mode (`status`): `active` or `ended`, derived from the mode (`stopped` is ended, `SessionStatus::for_mode`), plus `starting`/`running` on a paired-hub dispatch's local stand-in. Kernel `SessionStatus`. A row is stopped when its mode is `stopped` *or* its status is `ended`. | `status` meaning the fine state; a string compare against `"ended"` |
| **Display state** | What a client shows: the Session mode (the Hub's `ambientState` spellings read as the mode they stand for), overlaid, in the order they win, by: stopped (mode `stopped` or status `ended`), which reads **Paused** (stopped and in the shared open set without an `ended` mark), else **Archived** (hidden by the archive), else Ended; a pending Approval or Question; **Starting** (the roster's `starting: true`, or mode `unknown`). Paused and Archived apply only to a stopped Session. Composed from separate row facts (native `Session::display_state`, the TUI's `Agent::display_state`); none of them is a mode or a status value. | inventing a status value for an overlay; folding the status into the mode |
| **Spawn** | Create a new Session (`launch.spawn`). | `create`, `start`, `launch` for the act |
| **Launch** | The UI flow and parameters that assemble a Spawn (provider, model, effort, permission, host). | |
| **Resume** | Restart a Stopped Session. | `open` for this |
| **Pending request** | What blocks a Session on a person: an **Approval** (tool permission), a **Question**, or an **Elicitation** (MCP server form). Identified by `PendingRequestId`. | `card` outside UI code; `type Card = Option<String>` |
| **Decision** | How a Pending request was settled: subject, outcome, note, answers. Also a tool call the provider refused by itself (`blocked`), which was never a Pending request. A `ConversationItem` (`decision`) kept with the Conversation, naming the tool call it was about. It does not say who decided, and secret answers and Elicitation answers are left out. | `verdict` for the record; `resolved` |
| **Reaction** | One emoji of a fixed set (`workspacer_kernel::reactions`) that the user or the agent (`by`) leaves on one message of a Conversation, at most one each per message. Kept by the engine beside the Decisions, but not a `ConversationItem`: it can be changed or taken back. Names its message by `message_id`. Never starts a turn or settles a Pending request. Offered in the Lookout's chat only (`sessions.react`, `lookout.react`). | `like`, `emoji` for the thing itself |
| **Message** / **Message queue** | Text sent to a Session. The Hub holds the per-Session **Message queue** until the turn ends. | bare `queue` |
| **Turn** | One user message plus the agent's response, up to stop. | |
| **Turn end** | How a Session's last Turn ended: `finished`, `failed`, `limit`, `sign_in`, `stopped` (the user), `interrupted` (its process was stopped under it) or `blocked` (refused a permission without anybody being asked, and nothing worked after it), with the reason and the time. `TurnEnd` / `TurnOutcome` in the kernel, `last_turn` on the engine's row, `lastTurn` on the Hub's. Absent while a Turn runs. | reading success off a `working → idle` change |
| **Held queue** | Queued messages kept back because the last Turn did not finish (`queueHeld`). Derived from the Turn end; Send (`sessions.queueResume`) releases it. | `paused` (a refused or uncertain send) |
| **Quiet** | A Session mid-turn with no sign of life for minutes and no tool running (`quiet_since` / `quietSince`). Shown as "No activity for N min". | `stuck`, `hung`: nobody knows that it is |
| **Turn checkpoint** | The engine's git snapshots of a Session's work tree when a Turn starts and ends (`refs/workspacer/checkpoints/<session>/<turn>/{start,end}`), for every Provider: the Turn's diff, and "Restore files to before this turn" with Undo. Bus `sessions.checkpoints`, `sessions.turnDiff`, `sessions.restoreCheckpoint`. Not the Claude CLI's own file checkpoints behind `sessions.rewindFiles`. | `snapshot` (that is the Hub's Session projection), `rewind` for a restore |
| **Conversation** | The Session's item timeline as the engine captures it (`ConversationItem`). | `transcript` for the timeline |
| **Linked item** | What an agent made or touched, as an item of the Conversation: `board`, `pull_request`, `ticket`, `file` or `agent`. Has an `id`, a `link` that opens it, `by` (who) and `via` (how the engine knows). Stands beside what was said: it never ends or splits a message. `Linked` in the engine, `contracts/schemas/chat-item.schema.json`. | `artifact`, `card` for the item, `mention` (that is one action of a pull request or ticket) |
| **Transcript** | The provider's own on-disk log (Claude JSONL) that the engine reads. In native, the bounded rendered list stays `Transcript`, inside `conversation/`. | |
| **Plan** | The agent's to-do list; made of **Steps**. | `task list`, `tasks` |
| **Background task** | Work the provider reports running beside a turn (shell, async agent, teammate). | |
| **Subagent** | A *provider-native* sub-agent inside one Session (Claude Task, Codex collab). Has an `AgentId` inside its Session. | `child` |
| **Child session** | A *Hub* Session spawned by another Session (`parentSessionId`). | `worker` (except under Fleet), `owner`/`caller` session spellings |
| **Handoff** | Continue a Session with another Provider. | `updates::Handoff` (rename to `InstallerHelper`) |
| **Session move** | Continue a Session's work on another machine, uncommitted files included, in a new Session (`sessions.move`). The first Session stays and is **continued on** that machine. | `Handoff`, `transfer`, `migrate` |
| **Triage view** | The Sidebar's one list: the user's own Pin, Later and Done decide where a lineage sits, and the rest is in the order something last happened. There is no other view; builds up to and including 0.172.0 also had **Status** (sections by what each Session is doing), which `sidebar.set {view}` still keeps for them. | `inbox` |
| **Sidebar** | The session list native and `/m-next` share: sections, order, nesting, words and menus worked out by one set of rules (kernel `sidebar`), served to the phone as `sidebar.get`. | a client's own list rules |
| **Clear** | Hide a *finished* Child session or Subagent from every client's sidebar until it works again (`sidebar.clear`). Ends and archives nothing. | `archive`, `hide` for this |
| **Row mark** | What a sidebar row is at, as one colour at its edge: `waiting` (on somebody), `failed`, `finished` (unseen) or `working`; none when it asks nothing. Kernel `sidebar::mark::Mark`, `mark` on a sidebar row; counted above the list. | `badge`, `status dot` |
| **Open (list section)** | The Triage view's one list: every lineage not pinned, set aside for Later or Done, whatever it is doing. It has no heading. Kernel `SessionSection::Open`. | `active`, `inbox` |
| **Pin** | Keep a lineage root at the top of the Triage view in the user's order (`sessionTriage.pin`). Hub-shared; a Peer's Session is pinned in this Hub's list only, and so with Later and Done. | |
| **Later** | Hide a lineage root from the Triage view until a time, or until brought back (`sessionTriage.later`). Verb in UI: *Do later*. | `snooze` |
| **Done** | Move a lineage root to the Triage view's Done section **without ending it** (`sessionTriage.done`). Not Archive. Verb in UI: *Mark done*. | `settle`, `complete`, archive for this |
| **Resurface** | A Later or Done lineage coming back by itself because it needs the user (the hub decides), or by *Bring back*. | `wake` (that is a Fleet Manager wake) |
| **Merged (triage)** | A Done the hub makes because the session's own pull request was merged; `by: "merge"` in `session-triage.json`. | `auto-done`, `finished` |
| **Compaction** | The provider summarising a conversation out of its context. | |
| **Browser** | One Session's isolated headless browser in the Hub (`browser.*`), with its own cookies and its **Tabs**; the user's **Own browser** belongs to no Session. | `webview`; `browser` for the `/remote` web client |
| **Site** | A `scheme://host[:port]` origin that the user allows or refuses for a Browser. | `domain`, `origin` in UI copy |
| **Board** | A page an agent published for the user (`boards.*`), kept and served by the Hub in the user's design. Not a Workflow's artifacts, nor the build output that worktree artifact cleanup removes. | `page` alone in ids, `report`, `document` |
| **Recording** | The frames and steps of one agent run in a Browser, kept on the Hub's machine. | `capture`, `video`, `replay` for the thing itself |
| **Context window** | Token capacity of a model and its current fill. | bare `window` |
| **Outside conversation** | A conversation started with plain `claude` or `codex` in a terminal, found in the CLI's own transcript folder (`sessions.outside`). Not a Session until it is **continued** in a copy (`launch.continueOutside`); its transcript is never written. | `external session`, `terminal session`; `resume` for continuing one |

### Fleet, scheduling, usage, accounts

| Canonical term | Meaning | Avoid |
|---|---|---|
| **Fleet Manager** | A Session in the manager role (`isWakeTarget` on the wire). A parent is not automatically a manager. | `lead`, `orchestrator`, `supervisor` (keep that for process supervision) |
| **Worker** | A Child session dispatched by a Fleet Manager. Only this. | worker for machines; the native controller's `Worker` struct |
| **Dispatch** | A Fleet Manager handing work to a Worker; **Dispatch record** is its history. | `TaskStore`, `taskId` for this |
| **Wake** | The Hub nudging a Fleet Manager when watched Workers change. | |
| **Link update** | The Hub telling a Session what is new on a linked pull request or an attached ticket, or what the user decided about a ticket change it proposed. A user message by transport, never the user's words: clients draw a card, the Lookout skips it. | `wake`, `notification` for this |
| **Review session** | A Session that reads somebody else's pull request in a **review worktree** (marked `review` in its allocation file). Its link has the role `review`, not `author`. | "reviewer session" for a session whose own pull request is being reviewed |
| **Manager replacement** | Succession of a Fleet Manager role to a new Session. No longer started (dropped with Electron); its journal still records lineage. | handoff for this |
| **Workflow** | A multi-agent recipe run by the Hub. | |
| **Job** | A scheduled spec on the Hub; each execution is a **Run**. A job an agent proposes stays disabled until the owner approves it. The Lookout writes its own (`createdBy: lookout`, a plain spawn that usually names a **Skill**): on demand without approval, on a schedule only as a proposal. | `job` for in-flight futures (native `Worker.jobs`), `child_job::Job` (an OS job object, rename to `ProcessJob`) |
| **Skill** | A saved recipe for a repeated task (`skills/<name>/SKILL.md`). Workspacer's own ship in `services/hub-rs/assets/skills/`, one plugin per role. The user's own live in the Hub's store, `~/.workspacer/skills/`, not tied to a Provider; every new session in every Provider gets them as the `workspacer-user` plugin, and the Lookout writes them without approval when asked or when a pattern repeats (see `docs/triage-view-and-lookout.md`, *Skills and jobs*). | `playbook`, `macro`, `recipe` as a type name |
| **Work item** / **Work queue** | Placeable work waiting on a Host (`queue.*`). | bare `queue`, `item` |
| **Profile** | A local login identity for a Provider (a config dir). | |
| **Account** | The provider-side account a Profile is logged into; owns **Usage windows**. | profile/account used interchangeably |
| **Usage window** | A rate-limit window (5-hour, 7-day) with utilisation and reset time. | `Limits` (native has two unrelated `Limits`), bare `window` |
| **Routing** | Choosing Provider, model and account for a Spawn under limits. | |
| **Keep-warm** | Periodic prompt-cache refresh for idle Sessions. | |
| **Read mark** | Up to when any client had last looked at a Session's chat (`sessionRead`), kept by the hub; messages after it stand under the unseen line. Not the finished-turn mark (`sessionSeen`), which says a turn ended unopened. | `seen` alone, `last read message` |
| **Pre-warm** | Starting a Paused Claude stream Session's provider CLI when it is opened, before the message that Resumes it, so the Resume does not wait for the CLI to boot (`launch.prewarm`, `sessions.prewarmResume`, off by default). Held unseen until the `launch.spawn` with the same params adopts it; discarded when the user looks elsewhere or after its TTL. Not Keep-warm, which refreshes a prompt cache. | `keep-warm`, `preload`, `preconnect` for this |
| **Suggested prompt** | The next prompt Claude's CLI predicts for the user after a turn (`sessions.promptSuggestions`, off by default; the row's `promptSuggestion`). Offered in the empty composer, never sent by itself. | `autocomplete`, `completion` for this |
| **Lookout** | The one Session per Hub that watches the whole fleet on this machine and answers the user about it (`lookout.*`). Recorded in `lookout.json`; on while one is recorded. Not a Fleet Manager: it owns no tasks or workflows, the sessions it starts belong to the user, and only **Agent reports** from those (and a `notify_when` it armed) wake it. "Lookout" is the role's internal name (methods, tools, files, code, the `lookout` row flag, the `agents.lookout` config section); users never read it: they read its **Assistant name**. | `butler`, `monitor`, manager for this |
| **Agent report** | What a Session the Lookout started tells it, by itself: its last message when it finishes (once its own Children have too), a Pending request it waits on, or a `report_progress` note or message. The Hub marks such a Session at launch (`reportsToLookout`); the Lookout is not its parent. Kept in `lookout-reports.json` until the Lookout is free, then told several in one message (fleet message kind `report`). | `wake` for this in user-facing text; child, worker for the Session |
| **Assistant name** | The Lookout's user-facing, user-changeable display name, `agents.lookout.name`, default "Juno" (1 to 24 letters, digits, spaces, hyphens, apostrophes). Sent as `lookout.status`/`lookout.changed` `name`; every client shows it wherever the user reads about the Lookout (row, tooltips, menus, notices, "Moved by Juno", "From Juno" over a message it sent another agent), and the Lookout's doctrine and session label use it. In generic copy say "the assistant". | `Lookout` in user-facing text |
| **Lookout event log** | The Hub's record of fleet events (`finished`, `needsYou`, `resurfaced`, `triaged`, `spawned`, `ended`), each naming its lineage root (`rootId`). Kept whether or not a Lookout is open. Read as a **Briefing** (`lookout.briefing`). | `feed`, `timeline` |
| **Lineage summary** | One to three sentences about a lineage root and its members, made by the summary model as a rolling update led by the root's turns (every 3, or when the lineage settles, first waits on the user in a root turn, or ends; debounced, at most one per 10 minutes and a quarter of the hourly budget per lineage, none when nothing is new), Lookout open or not, unless running summaries are off (`agents.lookout.summaries`). Not a per-session turn summary. | `turn summary` |
| **Digest** | The "Since you last looked:" text the Hub prefixes to the user's message to the Lookout, one line per lineage. | `recap` (that is the Lookout recap) |
| **Lookout note** | A fact, preference, decision, promise or watch the Lookout keeps in the Hub (`lookout-notes.json`), append-only with supersede and forget. A note saved before kinds existed is a generic note. Never the Provider's own memory. | `memory` for one note |
| **Shared memory** | The notes agents share, whichever Provider they run on (`memory.*`, `agents.sharedMemory`, off by default): the User notes and each project's Project notes. Kept by the Hub in `project-memory.json`. It replaces the Provider's own memory for the Sessions that get it. | The Project brief; Lookout memory |
| **Project note** | One fact in the Shared memory about a project (one set per repository, worktrees included), saved by an agent under a topic (`key`). An update supersedes it. | `memory` for one note; Lookout note |
| **User note** | One fact in the Shared memory about the user, read in every project ("About you" in Settings). Not a Lookout note of kind `preference`, which only the Lookout reads. | `profile`, `preference` alone |
| **Lookout memory** | What the Hub carries from one Lookout conversation to the next: the Style profile, open promises and watches, the Lookout recap and, with running summaries off, the user's recent requests and other notes. Rendered as fenced hub-data blocks in a fresh conversation's first message and in `lookout.briefing`'s `memory`. | Provider memory, `CLAUDE.md` for this |
| **Style profile** | The user's newest `preference` notes, shown to the Lookout as "How the user likes to work". | `persona`, `profile` alone |
| **Lookout recap** | "Where we left off": a few sentences the summary model writes about the user's conversation with the Lookout, every 5 of the user's exchanges and before a reset, kept in `lookout-memory.json` (newest 4). Not a Lineage summary and not the Digest. | `summary` for this |
| **Captured note** | A note the summary model proposed from the user's and the Lookout's own words at a reset, saved with `origin: "capturedAtReset"`: only created, deduplicated or superseding a same-kind note of the same key outside any project; a preference or decision only when it is in the user's words; never from tool results, an agent or a Peer. | `auto-note` |
| **Fresh conversation** | A new Lookout conversation replacing the recorded one (a reset): asked for (`lookout.open {fresh: true}`, "Start fresh conversation"), after `agents.lookout.freshAfterIdleHours` without the user's messages, or when the Assistant folder changed. The ended one stays in `lookoutSessions`. | `restart`, `new chat`, `clear` |
| **Assistant folder** | The Lookout's own working folder: `~/.workspacer/lookout`, or `agents.lookout.cwd`. Never a project, the fleet root or the default folder. | `workspace` for this |
| **Peer tell** / **Peer ask** | One Hub's Lookout messaging (`lookout.tell`) or questioning (`lookout.ask`, model-free) a Peer's Lookout, one hop, rate-limited. | `chat`, `relay` for this |
| **Lookout triage** | A pin, unpin, Later, Done or restore the Lookout makes for the user (`lookout.triage`, tool `triage_lineage`), on a lineage root, with a reason; logged `by: "lookout"`. | `auto-triage` |
| **Fleet picture** | The Hub's live, model-free list of this Hub's lineages with their Triage state (`fleet` in `lookout.briefing` / `lookout.ask`); the first Digest of each Lookout conversation, fresh ones included, carries it as "Fleet now". | `snapshot`, `inventory` |
| **Catch-up** | A Lineage summary the Lookout asks for on demand, from the lineage's conversations (`lookout.catchUp`, tool `catch_up_lineage`), for one with no current summary. | `backfill` |
| **Fork ask** | The Lookout asking a read-only, one-shot fork of a running session a question (`lookout.askFork`, tool `ask_fork`); the session is not told and no Session appears. For a thread that cannot be forked a **reader** (a one-shot, tool-less model) answers from the stored conversation (`source: transcript`). | `interview`, `side question` |
| **Lookout resume** | The Lookout picking a stopped thread back up at the user's request (`lookout.resume`, tool `resume_session`): the same session with its history, the user's instruction as its next turn, still the user's session. | `revive`, `respawn` for this |
| **First tidy** | The one-time offer, per Hub, to mark long-idle lineages Done in one change (`sessionTriage.doneMany`), undone with `sessionTriage.restoreMany`. | `bulk archive` |
| **Peer binding** | The owner's record (`peerLink` on a token record, `workspacer token bind-peer`) that a credential this Hub minted is held by the Hub one of its links reaches, matched by that link's credential. | `pairing` for this |

### Workspace and topology

| Canonical term | Meaning | Avoid |
|---|---|---|
| **Project** | A folder known to the Hub's project registry. One canonical type: `KnownProject` becomes `Project`. | the 4 other native `Project` types; `repo` when you mean project |
| **Project path** | The directory that identifies a Project on its Host, as the wire spells it: the project registry key, a Launch's `cwd` and a Session's `cwd` (the directory its Provider CLI runs in, which is what clients file it under; a Worktree session's is the worktree directory). Kernel `ProjectPath`. Never normalized in the kernel: a call site that needs one key per directory normalizes there. | `cwd: String`, `dir`, `project` for the path; `PathBuf` on the wire |
| **Project group** | A named set of Projects. | `group` alone |
| **Project link** | The same Project on different Hosts (`projectLinks.*`). | `projects.*` for links (renamed) |
| **Worktree** | A git worktree created for a Session. | |
| **Project command** | A named command the owner saved for a Project, run with a button in a terminal of its own (`terminals.run`; stored under `scripts`). Setup commands are the ones a new Worktree runs by itself. | `script` in UI text, `task` |
| **Running server** | A program listening on a TCP port of the hub's machine that belongs to a Session, a terminal or a Session's folder (`sessions.servers`). | `git server` (the user's GitLab or Gitea), `MCP server` |
| **Host** | Any machine that can run Sessions for this Hub. The umbrella term in UI and prose. A Host is `local`, a Peer or a Node. | `machine` (except for power: `machine.power`) |
| **Peer** | A Host with **its own Hub**, linked by federation (`federation.*`, `hub:<peer>/…`). Symmetric: it has its own clients, sessions and owner. | |
| **Node** | A Host **without its own Hub**. It runs an engine that attaches to *this* Hub as a capability provider (`provider_relay`), and this Hub supervises it and controls its power (`nodes.wake/sleep`, Fly machines). | `worker`, `worker node`, `brain` |
| **Session move** | Taking a Session's work to the same Project on another Host (`session_move`). The app says "Continue on another machine" and "Continue on this computer". | handoff for this |
| **Pairing** | Granting a remote client (phone, web) a token. | |
| **Layout** / **Layout preset** | The live window arrangement (`layout.*`) / a saved one (`layoutPresets.*`). | `sessions.list/save/load/delete` and `layouts.*` for presets (renamed) |
| **Workspace** | The native window only. In code also one chat with its connection: the window's own, or a Side chat's. | |
| **Side chat** | A chat open beside the window's first one, on a Session of its own (`side_chat.rs`). | `pane`, `tab` |
| **Split** | Two or three chats shown together and kept as one row. | `layout`, `group` |

## In code today

- The kernel's `SessionMode` mirrors the engine's wire values
  (`unknown`, `input`, `responding`, `approval`, `question`, `stopped`), and
  `SessionStatus` the Hub's `status` stamp (`active`, `ended`, `starting`,
  `running`). Both keep an unknown wire value verbatim (`Other`). Neither
  has `Paused`/`Archived`: the display state is composed from the mode,
  `status`, the shared open set, `starting` and the archive. Native's is a
  typed enum (`sessions::display_state::DisplayState`, built by
  `Session::display_state`); the TUI's `Agent::display_state` is a string.
- `ProjectPath` holds a Session's `cwd` (claudemon's published
  `SessionSnapshot.cwd`) and the project registry's keys. It is transparent
  over `String` and does no I/O; normalization (the TUI's
  `projects::project_key`, the Hub's registry lookups) stays at the call site.
- The TUI keys its app state on kernel types (`SessionId`, `ProjectPath`,
  `HostName` for peer hubs and Nodes, `ProfileId`) and reads wire payloads
  through serde structs over them, not `["sessionId"]`. Native holds the
  status as `SessionStatus` and paths as `ProjectPath`; hub-rs reads the
  status as `SessionStatus` but still passes most paths as `String`.
- `Transport` has `pty` and `stream` on the wire today. `Rpc` and the Codex
  hybrid are target variants, not wire values yet.
- Bus method and event names come from `workspacer_kernel::vocabulary`, which
  is generated from `hub-vocabulary.json` (regenerate with
  `UPDATE_KERNEL_VOCABULARY=1 cargo test --test vocabulary` in
  `crates/workspacer-kernel`; the same test fails when they drift). Do not
  write a method string by hand in new code.
- Session controls are `sessions.*` (`sessions.sendMessage`,
  `sessions.approve`, ...), launching is `launch.*` (`launch.spawn`,
  `launch.models`, `launch.providers`), worker reports are `fleet.*`, and
  the session feed is `sessions.snapshot`, `sessions.statusline` and
  `sessions.conversation.<id>` (`sessions.stateChanged` is retired: its facts
  are on the snapshot row). Saved presets are
  `layoutPresets.*`, profiles `profiles.*`, the workflow runtime
  `workflows.request`, briefs `briefs.*`, project links `projectLinks.*`,
  a host's resources `hosts.resources`, and in-app notices
  `notifications.posted`. No `desktop.*` name remains (a kernel test checks).
  Only the hub-to-hub `agents.dispatchPrepare`/`agents.dispatchReplay`,
  `fleet.dispatch*` and `agent.dispatch.*` keep the old names; renaming them
  needs a bump of the hub protocol (`protocol::HUB_PROTOCOL`).
