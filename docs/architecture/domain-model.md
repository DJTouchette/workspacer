# Domain Model: Language, Contexts and Split Plan

Status: **agreed direction** (decisions recorded in §9), roadmap not started.
Scope: the native app (`apps/native`) and the code it ships with and talks to:
the hub (`services/hub-rs`), the session engine (`services/claudemon`), the
TUI (`apps/tui`, which adopts the kernel early) and the wire contracts
(`contracts/`, `services/hub-rs/assets/hub-vocabulary.json`). The Electron app
and its renderer (served as `/app`) are being retired. Nothing here keeps a
bus name alive for them.

> **Status update (2026-12):** the Electron app (`apps/desktop`, final release
> v0.170.0) and its `/app` web client have been deleted. Browsers and phones use
> the hub's built-in `/remote` and `/m` pages. The hub no longer serves `/app`
> or takes `--webapp-dir`; the agent skills and the Fleet Manager doctrine now
> live in `services/hub-rs/assets/` (`skills/`, `manager-doctrine.md`); and the
> contracts lost their TypeScript loaders. References below to the Electron app
> describe the plan as it was written.

This is light DDD. We want two things:

1. **One ubiquitous language.** Each concept has one name, used the same way
   in code, bus methods, docs and conversation.
2. **Bounded contexts that show in the tree.** Code is grouped by what it is
   about, not by which crate or which client first needed it.

Non-goals: repositories everywhere, event sourcing, CQRS frameworks,
rewrites. The approach is rename, move and type what already exists.

---

## 1. Why: what the code looks like today

The findings come from reading all three crates. Paths are examples, not a
complete list.

| Problem | Evidence |
|---|---|
| **One concept, many names** | A session is `agents.*` in bus methods, `sessionId` in every param, the `agent.snapshot` event, and "worker" in fleet code. Provider-agnostic live controls sit under `claude.*` and are also used for Codex (`claude.setPermissionMode`, `claude.revert`, `claude.setEffort`). |
| **One name, many concepts** | **queue:** session message queue (`sessions.queue*`) vs host work queue (`queue.*`). **worker:** a child session (`progress.rs`, `wakes.rs`) vs a remote machine (`nodes/`, `provider_relay/`) vs the native controller's reducer (`controller.rs:859`). **harness:** provider CLI (`harness_binaries.rs`) vs fake dev hub (`native/src/harness.rs`). **host:** the embedded backend owner (`native/src/host.rs`) vs a machine (`hosts.rs`). **window:** context window, usage window, `ConversationWindow`, UI window. **task:** plan step, background task, dispatch record (`TaskStore`), manager-request receipt. **engine:** claudemon, `LaunchEngine`, `keep_warm::Engine`. **Card / Receipt / Limits / Handoff:** each has 2–6 unrelated types. |
| **Same method under two names** | `config.save` / `desktop.saveConfig`, `claude.profiles.*` / `desktop.claudeProfiles*`, `claude.listModels` / `providers.listModels`, `agents.list` / `sessions.snapshots`, `fleetWorkflows.request` / `desktop.fleetWorkflowRequest`. |
| **`sessions.*` is a homonym** | `sessions.list/load/save/delete` (`hub-rs services/shell/stores.rs:98`) manage saved *layout presets*, not sessions. Five modules register `sessions.*` methods. |
| **`desktop.*` is a junk drawer** | 37 methods named after the Electron caller rather than a domain: pricing, profiles, worktrees, briefs, fleet review, manager requests, config, diagnostics. |
| **No types for identity** | No `SessionId`/`HostName`/`ProfileId`. Hub-rs had about 171 `["sessionId"]` index sites (34 left, §6). Session rows are `BTreeMap<String, Value>` (`runtime.rs:109`). Native `Session` has `state`, `provider` and `transport` as `String`. |
| **Domain types double as wire types** | claudemon `SessionState` is the state machine, the SQLite row and the published snapshot, kept apart only by serde attributes. Hub-rs reads it back as untyped JSON (`agent_lifecycle.rs:523`). No schema exists for the snapshot. |
| **No provider port** | claudemon has no provider trait. Dispatch is by string match (`daemon/spawn.rs:1119-1290`). `api.rs` has 87 provider literals and `spawn.rs` 102 (both counts include tests). Drivers mutate state through `SessionStore::update_state(FnOnce)` from about 6 modules. |
| **God objects in native** | `controller::View` holds every context's state. `Worker::complete` is a single match of about 700 lines. `features::Request` has about 75 variants and about 64 raw `backend.call("…")` strings. `model.rs` mixes the sessions, transcript, model catalog and composer contexts. |
| **UI reads wire JSON** | 26 `ui/` files touch `serde_json::Value`. There are 65 string-keyed `view.requests.get("slot")` lookups, 15 `may_call("claude.compact")` method strings in views, and hub config JSON pointers in `ui/hub_settings.rs`. |

What is already good and should stay: gpui is isolated behind a feature, and no
lib module imports `ui`. Native reaches the engine only over the bus; just
`backend.rs`, `host/*` and `harness_binaries.rs` link the crates. claudemon's
`Pending`/`PendingWrite` funnel is a real invariant-owning aggregate.
`ExecutionEngineV1` is a real port.

---

## 2. Ubiquitous language (glossary)

Rule: the **canonical term** is the only one used in new code, docs and
review. Terms in the *avoid* column get renamed when touched, or in the
dedicated rename PRs listed in §7.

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
| **Event** | A published fact (`namespace.pastTense`, e.g. `sessions.changed`). | snake_case `agent.state_changed`; singular/plural mismatch with methods |
| **Snapshot** | The Hub's published, client-facing projection of a Session. A wire type, not the engine's internal state. | |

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
| **Message** / **Message queue** | Text sent to a Session. The Hub holds the per-Session **Message queue** until the turn ends. | bare `queue` |
| **Turn** | One user message plus the agent's response, up to stop. | |
| **Conversation** | The Session's item timeline as the engine captures it (`ConversationItem`). | `transcript` for the timeline |
| **Linked item** | What an agent made or touched, as an item of the Conversation: `board`, `pull_request`, `ticket`, `file` or `agent`. Has an `id`, a `link` that opens it, `by` (who) and `via` (how the engine knows). Stands beside what was said: it never ends or splits a message. `Linked` in the engine, `contracts/schemas/chat-item.schema.json`. | `artifact`, `card` for the item, `mention` (that is one action of a pull request or ticket) |
| **Transcript** | The provider's own on-disk log (Claude JSONL) that the engine reads. In native, the bounded rendered list stays `Transcript`, inside `conversation/`. | |
| **Plan** | The agent's to-do list; made of **Steps**. | `task list`, `tasks` |
| **Background task** | Work the provider reports running beside a turn (shell, async agent, teammate). | |
| **Subagent** | A *provider-native* sub-agent inside one Session (Claude Task, Codex collab). Has an `AgentId` inside its Session. | `child` |
| **Child session** | A *Hub* Session spawned by another Session (`parentSessionId`). | `worker` (except under Fleet), `owner`/`caller` session spellings |
| **Handoff** | Continue a Session with another Provider. | `updates::Handoff` (rename to `InstallerHelper`) |
| **Session move** | Continue a Session's work on another machine, uncommitted files included, in a new Session (`sessions.move`). The first Session stays and is **continued on** that machine. | `Handoff`, `transfer`, `migrate` |
| **Compaction** | The provider summarising a conversation out of its context. | |
| **Context window** | Token capacity of a model and its current fill. | bare `window` |
| **Outside conversation** | A conversation started with plain `claude` or `codex` in a terminal, found in the CLI's own transcript folder (`sessions.outside`). Not a Session until it is **continued** in a copy (`launch.continueOutside`); its transcript is never written. | `external session`, `terminal session`; `resume` for continuing one |

### Fleet, scheduling, usage, accounts

| Canonical term | Meaning | Avoid |
|---|---|---|
| **Fleet Manager** | A Session in the manager role (`isWakeTarget` on the wire). A parent is not automatically a manager. | `lead`, `orchestrator`, `supervisor` (keep that for process supervision) |
| **Worker** | A Child session dispatched by a Fleet Manager. Only this. | worker for machines; the native controller's `Worker` struct |
| **Dispatch** | A Fleet Manager handing work to a Worker; **Dispatch record** is its history. | `TaskStore`, `taskId` for this |
| **Wake** | The Hub nudging a Fleet Manager when watched Workers change. | |
| **Manager replacement** | Succession of a Fleet Manager role to a new Session. No longer started (dropped with Electron); its journal still records lineage. | handoff for this |
| **Workflow** | A multi-agent recipe run by the Hub. | |
| **Job** | A scheduled spec on the Hub; each execution is a **Run**. | `job` for in-flight futures (native `Worker.jobs`), `child_job::Job` (an OS job object, rename to `ProcessJob`) |
| **Work item** / **Work queue** | Placeable work waiting on a Host (`queue.*`). | bare `queue`, `item` |
| **Profile** | A local login identity for a Provider (a config dir). | |
| **Account** | The provider-side account a Profile is logged into; owns **Usage windows**. | profile/account used interchangeably |
| **Usage window** | A rate-limit window (5-hour, 7-day) with utilisation and reset time. | `Limits` (native has two unrelated `Limits`), bare `window` |
| **Routing** | Choosing Provider, model and account for a Spawn under limits. | |
| **Keep-warm** | Periodic prompt-cache refresh for idle Sessions. | |

### Workspace and topology

| Canonical term | Meaning | Avoid |
|---|---|---|
| **Project** | A folder known to the Hub's project registry. One canonical type: `KnownProject` becomes `Project`. | the 4 other native `Project` types; `repo` when you mean project |
| **Project path** | The directory that identifies a Project on its Host, as the wire spells it: the project registry key, a Launch's `cwd` and a Session's `cwd` (the directory its Provider CLI runs in, which is what clients file it under; a Worktree session's is the worktree directory). Kernel `ProjectPath`. Never normalized in the kernel: a call site that needs one key per directory normalizes there. | `cwd: String`, `dir`, `project` for the path; `PathBuf` on the wire |
| **Project group** | A named set of Projects. | `group` alone |
| **Project link** | The same Project on different Hosts. | `projects.*` for links (rename to `projectLinks.*`) |
| **Worktree** | A git worktree created for a Session. | |
| **Host** | Any machine that can run Sessions for this Hub. The umbrella term in UI and prose. A Host is `local`, a Peer or a Node. | `machine` (except for power: `machine.power`) |
| **Peer** | A Host with **its own Hub**, linked by federation (`federation.*`, `hub:<peer>/…`). Symmetric: it has its own clients, sessions and owner. | |
| **Node** | A Host **without its own Hub**. It runs an engine that attaches to *this* Hub as a capability provider (`provider_relay`), and this Hub supervises it and controls its power (`nodes.wake/sleep`, Fly machines). | `worker`, `worker node`, `brain` |
| **Pairing** | Granting a remote client (phone, web) a token. | |
| **Layout** / **Layout preset** | The live window arrangement / a saved one. | `sessions.list/save/load/delete` for presets |
| **Workspace** | The native window only. | |

---

## 3. Bounded contexts and context map

Ten contexts plus a shared kernel. Each context owns its bus namespace(s),
which is how the split is enforced at the Hub.

| # | Context | Owns | Engine (claudemon) | Hub (hub-rs `services/`) | Native | Target namespaces |
|---|---|---|---|---|---|---|
| K | **Shared kernel** | ids, `Provider`, `Transport`, `SessionStatus`, `PendingRequestId`, wire framing | `protocol.rs` (PTY only today) | `protocol.rs`, `auth::Scope` | `bus.rs` | — |
| 1 | **Session Engine** | session state machine, provider adapters, transports, conversation capture, PTY, SQLite | `session/`, `providers/`, `daemon/`, `store/`, `wrapper/`, `execution.rs` | (consumed via `EmbeddedClient`) | — | engine REST (internal) |
| 2 | **Sessions** | live roster, Snapshots, live controls, Message queue, terminals, Pending-request decisions, open/seen/archive/kept sets | — | `sessions*`, `live_controls`, `live_streams`, `message_queue`, `terminals`, `snapshots`, `roster`, `agent_ops`, `session_open/seen/archive`, `kept_sessions`, `discovery`, `uploads`, `image_preview` | `model::Session`, `controller::Action`, `session_controls`, `queue`, `terminal`, `child_agents`, `background_tasks`, `codex_extras`, `provider_status`, `elicitation`, `questions`, `history` | `sessions.*` (absorbs `agents.*` controls and provider-agnostic `claude.*`) |
| 3 | **Conversation** (native-side read model) | timeline paging, rows, tool previews, diffs, plan, links | `session/conversation.rs`, `transcript.rs` | `live_streams` (feeds) | `model::{Item,Transcript,Row}`, `transcript`, `plan`, `diff`, `tool_preview`, `links`, `document`, `path_detect`, `reading`, `quotes`, `timing` | `sessions.conversation*` (read side of Sessions) |
| 4 | **Launch** | Spawn plan, lifecycle until ready, Provider CLIs, model catalog, launch instructions, Handoff | `daemon/spawn.rs`, `harness_bin.rs` | `agent_spawn`, `spawn_plan`, `agent_lifecycle`, `session_facade`, `launch_instructions`, `harness_binaries`, `dispatch_templates`, `models` | `launch`, `controller::NewSession`, `handoff`, `harness_binaries`, model naming in `model.rs` | `launch.*` (`spawn`, `fork`, `continueOutside`, `handoff*`, `models`, `providers.*`) |
| 5 | **Fleet** | Fleet Manager, Workers, Wakes, progress, thresholds, worker results, review, Dispatch records, Manager replacement, briefs, Workflows | — | `wakes`, `progress`, `thresholds`, `fleet_messages`, `worker_results`, `manager_replacements`, `manager_requests`, `task_store`, `briefs`, `workflows`, `workflow_runtime`, `workflow_artifacts`, `desktop_workflows` | `transcript::Fleet*`, fleet roster in `controller`, `navigation` lineage | `fleet.*`, `workflows.*`, `briefs.*` |
| 6 | **Scheduling** | Jobs and Runs, Work queue, placement | — | `jobs`, `work_queue` (minus project links), `host_resources` | `jobs`, work-queue half of `hosts` | `jobs.*`, `workQueue.*` |
| 7 | **Usage & Routing** | Usage windows, pricing, analytics, routing policy, limits, keep-warm | `session/usage*.rs`, `account_usage.rs`, `pricing.rs`, `prompt_cache.rs` | `routing`, `limits`, `usage_prefs`, `pricing`, `analytics`, `keep_warm`, `thresholds`? | `usage`, `model::{Limits,PromptCache,ContextUsage}` | `usage.*`, `routing.*`, `pricing.*`, `analytics.*` |
| 8 | **Accounts** | Profiles, Accounts, login | — | `profiles`, `profile_accounts`, `account_setup` | (settings views) | `profiles.*` |
| 9 | **Workspace** | Projects, groups, links, files, git, worktrees, pull requests, tickets, search, library | `worktree_admission.rs` | `files`, `filewatch`, `git`, `worktrees`, `pull_requests`, `tickets`, `project_groups`, project links from `work_queue`, `search`, `library*`, `paths` | `projects`, `project_groups`, `project_links`, `pull_requests`, `tickets` | `projects.*`, `projectGroups.*`, `projectLinks.*`, `fs.*`, `git.*`, `worktrees.*`, `pr.*`, `tickets.*`, `library.*` |
| 10 | **Topology** | Hosts, Peers, nodes, pairing and remote access, push, machine power, quiescence | — | `nodes`, `machine_power`, `quiescence`, `host_status`, `host_chores`, `remote_admin`, `remote_dispatch`, `session_move`, `push`, `federation`, `provider_relay` | `hosts` (host half), `remote`, `host/` (embedded backend) | `hosts.*`, `nodes.*`, `federation.*`, `remote.*`, `push.*`, `machine.*` |
| — | **Browser** ([browser.md](browser.md)) | Browsers, Tabs, Sites, Recordings | — | `browser` | `browser` | `browser.*` |
| — | **Boards** ([boards.md](boards.md)) | pages agents publish, their pictures, the design and its server | — | `boards` | `conversation::boards`, `shell::boards` | `boards.*` |
| — | **App shell** (generic, not a domain) | config, layout and presets, appearance, updates, diagnostics, UI assets | — | `config`, `layout`, `stores`, `ui_assets`, `html_card`, `provider_utilities`, `capability_inventory` | `appearance`, `navigation::Settings`, `updates`, `diagnose`, `instance`, `data_dir`, `perf` | `config.*`, `layout.*`, `layoutPresets.*`, `ui.*`, `app.*` |

**Relationships** (upstream → downstream):

```
            Session Engine (claudemon)
                   │  customer/supplier — today untyped JSON over EmbeddedClient
                   ▼  → add an ACL: typed SessionSnapshot DTO + schema
   ┌──────────── Hub (hub-rs) ─────────────┐
   │ Launch → Sessions ← Fleet → Scheduling │   Usage & Routing feeds Launch
   │            ▲            Workspace,      │   Accounts feeds Usage & Launch
   │            └─ Topology (peers relay)    │
   └──────────────────┬─────────────────────┘
                      │  Published Language = hub-vocabulary.json (+ DTO schemas)
                      ▼  conformist clients, each with its own ACL
            native · /app web · TUI · phone
```

The Hub-to-client seam is a **Published Language**: the bus vocabulary plus
DTO schemas. Each client keeps an **anti-corruption layer** that parses
wire DTOs into its own read models. In native, that layer is the `wire/`
module proposed below and is the only code allowed to touch
`serde_json::Value`.

---

## 4. Target layout

### Shared kernel crate (small, on purpose)

`crates/workspacer-kernel` is its own crate, a path dependency of claudemon,
hub-rs, native and the TUI. There is no root Cargo workspace today, and none
is needed for this. It has no I/O, depends only on serde and uses edition
2021, so claudemon (2021) and the rest (2024) can both take it.

Why its own crate rather than inside hub-rs: claudemon sits *below* hub-rs,
and the TUI must not link hub-rs. A kernel inside hub-rs would make the
engine depend on the control plane, or force a copy.

Contents:

- **Ids:** `SessionId`, `AgentId` (subagent within a session),
  `PendingRequestId`, `JobId`, `HostName`, `ProfileId`, and the path
  `ProjectPath` (a Session's `cwd`, a registry key; no normalization).
  `#[serde(transparent)]` newtypes, so the wire does not change.
- **Enums:** `Provider` (with `Unknown(String)` so newer hubs still parse),
  `Transport`, `SessionMode` (the engine's fine state) and `SessionStatus`
  (the Hub's `active`/`ended` stamp derived from it, plus the paired-dispatch
  `starting`/`running`). Paused, Archived and the roster's Starting mark are
  separate row facts, not status values (see the glossary's *Display state*).
- **Consts:** method and event name consts generated from
  `hub-vocabulary.json`, so a method string is written once.
- **Sidebar rules** (`sidebar`, `model_name`): what the session list shows.
  Reviewed in because two programs must reach the same answer from the same
  rows: native, which draws without its hub, and the hub, which draws for the
  phone. Pure functions over a `Row` trait each side implements.

Used by claudemon, hub-rs, native and the TUI. Anything that wants to go in
the kernel needs a reason in review: a kernel that grows into a "common"
crate defeats the point.

### Native (`apps/native/src`)

```
kernel → re-export of workspacer-kernel
wire/          bus.rs, backend.rs, methods.rs (consts), dto/<context>.rs   ← only place Value lives
sessions/      session.rs (read model, was model::Session), controls.rs (Action),
               pending.rs (approval/question/elicitation), message_queue.rs, terminal.rs,
               subagents.rs + children.rs (split child_agents), background_tasks.rs,
               codex_extras.rs, provider_status.rs, history.rs, state.rs (SessionsState)
conversation/  transcript.rs (Item/Row/Transcript from model.rs), plan.rs, diff.rs,
               tool_preview.rs, links.rs, document.rs, path_detect.rs, reading.rs, quotes.rs, timing.rs
launch/        launch.rs, new_session.rs, model_catalog.rs (model naming out of model.rs), handoff.rs,
               provider_cli.rs (was harness_binaries.rs)
fleet/         roster.rs, jobs.rs, work_queue.rs (from hosts.rs)
usage/         usage.rs, usage_window.rs, prompt_cache.rs, context_usage.rs
workspace/     projects.rs, project_groups.rs, project_links.rs, pull_requests.rs
topology/      hosts.rs, remote.rs
shell/         controller/ (loop + per-context handlers), settings.rs, appearance.rs, updates.rs,
               diagnose.rs, instance.rs, data_dir.rs, perf.rs, ui_requests.rs
embedded/      backend_owner.rs (was host.rs), rust_local.rs, electron_import.rs (delete with Electron)
dev/           fixture_hub.rs + catalog (was harness.rs), live.rs
ui/            same context folders: ui/sessions/, ui/conversation/, ui/launch/, …
```

Controller and `model.rs` refactors are in §6.

### Hub (`services/hub-rs/src/services`)

Group the about 90 flat modules into context folders, matching the table in §3:

```
services/
  sessions/   launch/   fleet/   scheduling/   usage/   accounts/
  workspace/  topology/ shell/   platform/ (config, paths, atomic_persist, owned_process, state_paths)
```

Done (step 17): the folders exist, and each context's `mod.rs` names what it
owns and has one `install`. `services/namespaces.rs` maps every namespace to
its owner and lists today's misplaced methods as exceptions, and
`headless_completeness` fails on a registration outside that table. Native's
`services::models` and `services::machine_power` paths are re-exported.

Done (step 18): startup is two explicit phases in `services/mod.rs`.
`Services::build` constructs every handle more than one context (or the
runtime) shares, once, in data-flow order (shell config and layout, Fleet's
replacement state, Launch's lifecycle, routing, the snapshot enrichers,
Workspace's worktrees and pull requests, the workflow runtime, wakes and
workflow artifacts, the spawn coordinator, the session view sets, terminals
and live streams, the work queue and jobs). Then each context's
`install(&mut Registrar, &Services)` registers its handlers; no install
publishes a service for a later one. A service only one context uses is built
inside that install, and what the runtime runs afterwards (watchers, remote
dispatch's origin, receiver and paired workers) comes back in
`services::Running`. `runtime::Options` is host configuration again; its only
other fields are the shared session maps a host may seed and the injections
fixtures use (`routing`, remote dispatch execution and delivery, the upstream
layout).

The `Registrar` (`runtime/registrar.rs`) is the handler table:

- `enter`/`leave` record which context registered each method, and a test
  (`every_registered_method_belongs_to_the_context_that_installed_it`)
  **rejects** a method outside the context's namespace list, over the
  exceptions in `services/namespaces.rs`;
- `handler` **panics** on duplicate registration, naming both sites;
  `fallback_handler` installs a default only if no owner registered first,
  and `replace_handler` is the explicit override (step 15).
  `headless_completeness` checks the production set against the vocabulary;
- has no alias support, by design (see §5).

`Options::handler` remains the host's builder over its own `Registrar`.

Session rows move from `BTreeMap<String, Value>` to a typed `SessionSnapshot`.
Do this incrementally: start with a typed view over the `Value`, holding
`id`, `status`, `provider`, `parent` and `cwd`, before replacing the storage.

Done (step 20, first half): the projection and the paired-worker proxies are
`sessions::row::Rows`, keyed by the kernel `SessionId`, and readers go
through `sessions::row::SessionRow`, a borrowed view with `id`, `provider`
(`provider_wire` when an absent provider must stay distinguishable),
`mode`, `transport`, `status`, `ended`, `parent`, `cwd`, `job_id`,
`is_wake_target`, `hub` and `is_remote`. Storage is still `Value`: a row is
the engine's `SessionSnapshot` after `snapshots::compat` plus the camelCase
fields the Hub adds. `row::tests::every_engine_snapshot_case_reads_through_session_row`
reads every golden case in `contracts/schemas/session-snapshot-cases.json`
through `compat` and `SessionRow`, so an engine snapshot change the Hub
cannot read fails hub-rs CI as well as the engine's.

### Engine (`services/claudemon`)

- **Provider port.** Add a `ProviderAdapter` trait: `spawn`, `send`,
  `decide`, `answer`, `set_model`, `set_permission_mode`,
  `replay_conversation`, `subagent_conversation`, and capability flags.
  Move the per-provider branches out of `daemon/api.rs` and
  `session/store.rs` into the adapters. `spawn.rs` dispatch becomes a lookup.
- **Snapshot DTO.** Split `SessionState` (internal) from `SessionSnapshot`
  (published), with a JSON schema in `contracts/session-snapshot.schema.json`
  that hub-rs and native are tested against.
- **Split `SessionStore`** (about 35 `DashMap`s) into a `SessionRegistry` that
  owns `SessionState` writes through named methods, a `PtyHub` that owns
  PTY handles, output and paste handling, and `ManagedChannels`. Replace
  `update_state(FnOnce)` call sites with intention-named methods
  (`set_goal`, `record_compaction`, …).
- **Split the large provider files along existing seams**, e.g.
  `codex/{translate,requests,client,spawn,turns}.rs`. Move the
  `claude_stream.rs` context-inventory scanner (`:836-1280`) out of the
  adapter.

---

## 5. Bus vocabulary cleanup

**Rule: one name per method and no aliases.** A rename changes the handler
and every in-tree caller in the same PR. In-tree callers are:

- native and the TUI;
- the phone client (`services/hub-rs/assets/web/m-next`, `mobile.html`, `remote.html`);
- hub-internal `client.call("…")` sites;
- the MCP method map (`hub-rs/src/mcp.rs`);
- the example plugins under `plugins/`;
- `hub-vocabulary.json` and `contracts/`.

The Electron renderer is not updated; it breaks on purpose.

Three exceptions, because the other side can run a different version:

- **Hub-to-hub methods.** These are federation qualified calls
  (`hub:<peer>/queue.submit`), remote dispatch (`agents.dispatchPrepare`,
  `agents.dispatchReplay`, `fleet.dispatchCapabilities`) and the Node health
  probe (`brain.info`, answered by Fly Nodes). A peer or node on an older
  build calls or answers the old name. Rename these only together with a
  bump of the hub protocol version in the hello, and refuse mismatched peers
  with a clear error. Otherwise leave them as they are.
- **MCP tool names** (`close_session`, `adopt_workers`, …). They are a
  contract with agents and with prompts already written. Keep the tool names
  and change only the method each one maps to.
- **The plugin API** (`fs.watch` and `fs.unwatch`, which
  `plugins/examples/editor` declares). Rename only with a plugin manifest
  version.

### 5a. Renames

| Today | Target | Callers to update |
|---|---|---|
| `agents.sendMessage/rename/close/review/setGoal/clearGoal/windowsSandboxSetup/orphans/reparent/notifyWhen/reportProgress/summarizeStatus/list` | `sessions.*` (`agents.list` merges into `sessions.snapshots`) | native, TUI, phone, MCP |
| `claude.approve/answer/signal/compact/revert/rewindFiles/setModel/setEffort/setPermissionMode/setFastMode/mcpReconnect/gate/sessionsForDir` | `sessions.*` | native, TUI, phone, MCP |
| `agents.spawn/fork`, `claude.handoff*Brief` | `launch.*` | native, TUI, phone, MCP, jobs/work queue (hub-internal) |
| `claude.listModels`, `providers.listModels/checkAll` | `launch.models`, `launch.providers` | collapses a duplicate |
| `sessions.list/load/save/delete` (layout presets) + `layouts.*` | `layoutPresets.*` | MCP (`list_saved_sessions` → keep the tool name) |
| `claude.profiles.*`, `desktop.claudeProfilesAdd/Update` | `profiles.*` | MCP, hub-internal |
| `desktop.fleetWorkflowRequest`, `fleetWorkflows.request` | `workflows.request` | hub-internal, MCP |
| `brief.*` | `briefs.*` | MCP, hub-internal |
| `queue.*` | `workQueue.*` | native, hub-internal; `queue.submit` is hub-to-hub (exception) |
| `projects.*` (links, in `work_queue.rs`) | `projectLinks.*` | native |
| `app.getCwd` | `fs.cwd` | MCP |
| events `agent.*`, `agent.state_changed`, `projects.linksChanged`, `notify.post` | `sessions.*`, `sessions.stateChanged`, `projectLinks.changed`, `notifications.posted` | all subscribers |

**Done: Sessions, Fleet and Launch (part 1 of step 16).** One commit per
family; every in-tree caller moved with it.

| Old | New |
|---|---|
| `agents.sendMessage/rename/close/review/setGoal/clearGoal/windowsSandboxSetup/orphans/reparent` | `sessions.*` (same verb) |
| `agents.list` | merged into `sessions.snapshots` (same handler, same rows) |
| `agents.notifyWhen`, `agents.reportProgress` | `fleet.notifyWhen`, `fleet.reportProgress` (Fleet owns them) |
| `claude.approve/answer/signal/compact/revert/rewindFiles/setModel/setEffort/setPermissionMode/setFastMode/mcpReconnect/gate/sessionsForDir` | `sessions.*` (same verb, no collision) |
| `agents.spawn`, `agents.fork` | `launch.spawn`, `launch.fork` |
| `claude.handoffBrief/handoffAgentBrief/handoffSummaryBrief` | `launch.*` (same verb) |
| `claude.listModels`, `providers.listModels` | one handler, `launch.models` |
| `providers.checkAll` | `launch.providers` |
| events `agent.snapshot`, `agent.state_changed`, `agent.statusline`, `agent.conversation.<id>` | `sessions.snapshot`, `sessions.stateChanged` (since retired, §5b), `sessions.statusline`, `sessions.conversation.<id>` |

Decisions taken on the way:

- `launch.models` dispatches on `provider`. Absent or `claude`, it answers
  Claude's alias catalog object (what `claude.listModels` returned), its
  `aliases` led by the login's own `/model` rows when the engine has them
  (`GET /providers/claude/models`, read from Claude Code's `initialize`
  reply); any
  other provider, that Provider CLI's model rows for `cwd` (what
  `providers.listModels` returned, which refused `claude`). The two shapes
  stay: native, the phone and the routing sampler read both today.
- The handoff briefs are `launch.*` but the session live controls still
  compose them, so they were Sessions exceptions in `services::namespaces`
  (part 2 moved their registration into Launch).
- Kept: `agents.dispatchPrepare`, `agents.dispatchReplay` and the
  `agent.dispatch.*` events (hub-to-hub). `agents.summarizeStatus` is not
  renamed yet: no Rust handler serves it (the MCP status summary falls back
  without it).
- Federation forwards `sessions.*` and `agent.dispatch.*` instead of
  `agent.*`, and remote dispatch asks a peer for `launch.spawn`; peers and
  Fly Nodes need this build (part 2 added the hub protocol version).
- The surface contract records each rename in `renamedMethods` and each
  merge as a `droppedMethods` entry with `mergedInto`;
  `tools/capability-source-check` carries the policy decisions and original
  bindings over to the new names. The captured `contracts/hub-bus-cases.json`
  corpus keeps old names because its source is the frozen Electron app.
  `assets/library-starters.json` (a plugin-writing prompt seeded into new
  Libraries) once did too; it now names the current methods.

**Done: the rest of the namespaces (part 2 of step 16).** One commit per
family; every in-tree caller moved with it.

| Old | New |
|---|---|
| `sessions.sessionsForDir` | `sessions.forDirectory` |
| `sessions.list/load/save/delete` (presets), `layouts.list/save/delete` | `layoutPresets.list/load/save/delete` (one store; `layouts.*` merged) |
| `claude.profiles.add/list/remove/update`, `desktop.claudeProfilesAdd/Update` | `profiles.*` (the desktop pair merged) |
| `fleetWorkflows.request`, `desktop.fleetWorkflowRequest` | `workflows.request` (the owner wrapper merged) |
| `brief.append/archive/check` | `briefs.*` |
| `projects.links/linkMatrix/setLink/removeLink`, event `projects.linksChanged` | `projectLinks.list/matrix/set/remove`, `projectLinks.changed` |
| `app.getCwd` | `fs.cwd` |
| `pr.link/unlink/session` | `sessions.linkPullRequest/unlinkPullRequest/pullRequest` |
| `host.resources` (method and event) | `hosts.resources` |
| `desktop.diagnose`, `desktop.htmlCardReadDiff`, `desktop.downloadProjectIcon`, `desktop.providerReadiness` | `app.diagnose`, `ui.htmlCardDiff`, `ui.downloadProjectIcon`, `launch.providerReadiness` (still owner-only) |
| `desktop.saveConfig` | merged into `config.save` |
| `agents.summarizeStatus`, `fleet.dispatches` (and MCP `summarize_agent_status`, `list_dispatches`) | removed |
| event `notify.post` | `notifications.posted` |

Decisions taken on the way:

- Layout presets keep the richer saved-session store (load, summaries, the
  legacy tab form) and its `sessions/` folder, so saved presets survive; the
  layout-template store and its `layouts/` folder go. `layoutPresets.delete`
  also takes `{id}`, the MCP `delete_layout` spelling of a preset name.
- A session's pull request link is Sessions' (it is keyed by session, held
  and republished by the session service), so it moved into `sessions.*`;
  the provider reads and writes stay Workspace's `pr.*`. Opening a pull
  request (`pr.create`, with `pr.draft` to propose its text) is Workspace's
  too; when it names a session, Workspace asks Sessions to link it
  (`Sessions::link_opened_pull_request`, the same checks as
  `sessions.linkPullRequest`) rather than writing the link itself.
- Registration follows ownership through the shared services: Workspace
  registers `projectLinks.*` over the store the work queue keeps, Topology
  registers `hosts.resources` over the work queue's sample, and Launch
  registers the handoff briefs (composed by the session live controls) and
  `launch.providerReadiness` (over the provider utilities).
- `config.save` keeps host-trusted keys only from the server owner's own
  connection, which is what `desktop.saveConfig` was for. The four renamed
  `desktop.*` methods stay owner-only through the `ownerMethods` manifest
  (`auth::owner_service`), and any `desktop.*` call is refused.
- `services::namespaces` keeps five exceptions: the hub-to-hub
  `agents.dispatchPrepare`, `agents.dispatchReplay`,
  `fleet.dispatchCapabilities` and `fleet.dispatchTargets`, and
  `fleet.quiescence`, which user-authored jobs and the CLI address by name.
  `queue.*` and `brain.info` are owned where they are.
- The hub protocol is now versioned (`protocol::HUB_PROTOCOL`, 2): peers and
  Nodes of another protocol are refused with a logged, user-visible reason
  (`docs/hub-federation.md`, decision 4).
- `assets/launch-instructions.json` was generated from the frozen Electron
  app (`managerDoctrine.ts`) and still mentioned `list_dispatches`. Since the
  Electron deletion it is generated from `assets/skills/` and
  `assets/manager-doctrine.md`, and the doctrine no longer names either
  removed tool.

### 5b. Deletions (Electron-only)

These 48 methods have no caller in native, the TUI, the phone client, MCP,
plugins or other hub code. I checked each with a reference sweep over all
225 vocabulary methods. **Decision: delete all of them.** The features below
are dropped with Electron and will not be built in native.

| Feature dropped | Methods |
|---|---|
| Pure Electron plumbing (no loss) | `desktop.filePickerList`, `desktop.readFileBytes`, `desktop.installUiFont`, `ui.fonts`, `app.supervisorHome`, `plugins.prepareLaunch`, `sessionOpen.set` |
| Already dead: no Rust handler or no caller | `replay.open/read/seek/diff/close` (also remove from `plugins/examples/transcript-timeline`), `push.unsubscribe` |
| Claude profile accounts UI (add/remove account, login status) | `desktop.claudeProfilesAccounts`, `desktop.claudeProfilesAddAccount`, `desktop.claudeProfilesLoginStatus`, `desktop.claudeProfilesRemove` |
| Pricing overrides | `desktop.pricingGetRates`, `desktop.pricingSaveOverrides` |
| Fleet review board | `desktop.fleetReviewRead`, `desktop.fleetReviewForget` |
| Brief board UI (the `briefs.*` MCP side stays) | `desktop.loadBriefBoard`, `desktop.moveBriefCard` |
| Manager replacement, request prepare, dispatch history, task inspector | `desktop.managerReplacement`, `desktop.managerRequestPrepare`, `desktop.dispatchHistoryRead`, `desktop.taskInspectorOpen/Edit` |
| Workflow agent viewer | `desktop.workflowAgentConversation`, `desktop.workflowAgentTranscript` |
| Worktree management UI | `desktop.worktreeCreate/Info/Remove` |
| Host status panels | `desktop.agentRuntimeStatus`, `desktop.keepWarmHeartbeats`, `desktop.sessionGrantReconcile`, `desktop.toolsStatus`, `desktop.agentSuggestTitle` |
| Federation peer config editor | `federation.peersConfig`, `federation.savePeersConfig` |
| Sharing info, usage pacing, commit numstat | `remote.sharingInfo`, `usage.pacingSchedule`, `usage.setPacingSchedule`, `git.commitNumstat` |

One event went the same way after the methods: `sessions.stateChanged`. Its only
publisher was the hub's external-claudemon link, which only the Electron app
started, and native, `workspacer serve` and Fly Nodes never published it. Its
`{sessionId, hookEvent, mode, cwd}` is a subset of the `sessions.snapshot` row
(`last_event` carries the hook name), so `remote.html` and the example plugins
moved to `sessions.snapshot`, the topic left `hub-vocabulary.json` and the
kernel, and `contracts/backend-capabilities.json` records it under
`droppedEvents` with `mergedInto`.

Not deletable, although Electron is their only *client*: `agents.dispatchPrepare`,
`agents.dispatchReplay` and `fleet.dispatchCapabilities` are hub-to-hub, and
`fs.watch`/`fs.unwatch` are plugin API.

**Delete the entry points, not shared services.** Most of these methods
are thin handlers over services that other contexts still use:

- `worktrees` (spawn, lifecycle, cleanup chores);
- `manager_replacements` and `manager_requests` (fleet core: wakes,
  sessions, workflows, remote dispatch);
- `fleet_review` (sessions, spawn, wakes) — deleted whole after all;
- `pricing` (analytics);
- `profile_accounts` (account setup, live controls);
- `provider_utilities` (titles, spawn plan);
- `desktop_workflows` (workflow artifacts).

For these, remove the handler and then any function that only the handler
reached. Done in the follow-up cascade: `fleet_review` went whole (nothing read
the evidence it captured), `Worktrees::create`/`remove` went, the manager
replacement service went (the journal stays for lineage, and startup settles
handoffs an older build left open), and request capture went with
`desktop.managerRequestSend`, which nothing could feed any more. Modules registered from `services/mod.rs` alone (`host_status`,
`usage_prefs`, and `ui_assets` once `ui.fonts` and `desktop.installUiFont`
go) are candidates for deleting whole; confirm with a reference check at
deletion time. After this cleanup `desktop.*` is empty and the namespace
is gone.

---

## 6. God-object refactors

These are allowed to change structure, not behaviour. Each is a sequence of
small PRs that keep tests green.

### Native

- **`controller::View`** (every context's state in one struct) becomes a
  struct of slices: `sessions`, `conversation`, `launch`, `fleet`, `usage`,
  `workspace`, `topology`, `shell`. Do it in three steps:
  1. Move fields into the slices.
  2. Change views to borrow the slice they render.
  3. Make each slice's fields private behind query methods. The UI stops
     reaching into `Arc<Value>` documents (`session_open`, `session_unseen`,
     `project_registry`, `usage`); each slice exposes typed answers such as
     `is_paused(id)`, `unseen(id)` and `accounts()`.
- **`View.requests: BTreeMap<&str, RequestState>`** (65 string lookups)
  becomes typed `Slot<T>` fields on the owning slice: `Slot<Vec<jobs::Job>>`,
  `Slot<hosts::Snapshot>` and so on. A slot holds the parsed domain type,
  not `Value`.

  *Status:* `View` is split into `sessions::state::SessionsState`,
  `conversation::state::ConversationState`, `launch::state::LaunchState`,
  `fleet::state::FleetState`, `usage::state::UsageState`,
  `workspace::state::WorkspaceState`, `topology::state::TopologyState` and
  `shell::state::ShellState`. The shared session sets, the usage report and
  the project registry are parsed in `wire::dto` on arrival and read
  through typed queries. Every slot whose reply a view reads is a
  `requests::Slot<T, R>` on its slice (listed with `typed_slots!`, `R` the
  context's request type, `T` parsed by a `wire::dto` or context `Reply`
  impl): history and child transcripts, review (status, diffs, log, turn
  line counts, card diffs), the file viewer, explorer and folder picker,
  project inspection and icons, pull request lookups, setup and provider
  CLIs, titles, the terminal shell, hub settings, diagnose and updates,
  besides jobs, hosts, remote access, project groups and links. Slots whose
  views need only their status hold `requests::Done`. `View::requests` is
  gone: the fourteen requests it still keyed by name are slots on their
  slice. The project registry read, save and touch hold the `Registry`
  snapshot they answered (the slice keeps the newest of all), and a link
  change the hub's links (`SavedLinks`). Ten stay status-only, each with
  its reason on the field: the shared archive/open/seen reads and writes
  (`apply` folds the document into the typed sets), `session-end` and
  `session-forget` (an acknowledgement; the snapshot or `apply` carries
  the change) and `pr-link` (the link arrives on the session row).
  `tests/ui_boundary.rs` fails when a non-test file under `ui/` names
  `serde_json`. One allowance is left, limited to two lines: the syntax
  palette builds gpui-component's `ThemeStyle` (private fields, serde only).
  The pending question card is a `sessions::question_card::QuestionSet`,
  the subagent inventory a list of `child_agents::Subagent` (both decoded
  in `wire::dto::session`), and structured result cards parse in
  `conversation::structured_result`.

  *Status (wire decoding):* the controllers and context requests no longer
  index reply JSON. Snapshot events laid over a fleet read in flight and
  the row a launch or fork names before the hub lists it are a typed
  `wire::dto::session::SessionPatch` (identity, mode, status, cwd and the
  pending documents `Session::merge` reads). Spawn, fork, shell and PTY
  receipts name their session through `named_session` (a kernel
  `SessionId`); action replies (`ActionReply`), `{ok, error}`
  acknowledgements (`decode::Ack`), conversation page headers, job starts,
  task-log owners, cleanup receipts, the `agents` config section and file
  writes are serde structs in `wire::dto`, read with the leniency of
  indexing a `Value` (`decode::object`, `lenient`, `exactly_true`). The
  raw `["sessionId"]` reads left in native are the fixture hub's own row
  store (`dev/fixture_hub`); what remains in the context requests builds
  outbound parameters. The skill and workflow inventories decode in
  `wire::dto::session` into `sessions::inventory::{Skill, WorkflowRun}`
  (a fleet overlay folds runs back through `workflow_rows`), and a pending
  approval into a `sessions::approval::Approval` (the label, summary, plan,
  details and session-scoped "Always allow" options its card shows, the
  `requestId`, and a revision of the whole document so an unseen change
  still reads as a new Approval).

  *Status (Display state):* `Session` keeps the engine's `mode` and the
  hub's `session_status` apart (an `ended` status no longer rewrites the
  mode; a later row naming a mode without a status supersedes an `ended`
  stamp). `sessions::display_state::DisplayState` is the glossary's
  Display state, built only by `Session::display_state(Overlays)`:

  | Row facts (first match wins) | Display state |
  |---|---|
  | stopped (mode `stopped`/`ended`, or status `ended`) and paused | `Paused` |
  | stopped and archived | `Archived` (labelled Ended) |
  | stopped | `Ended` |
  | pending Approval / Question | `Approval` / `Question` |
  | `starting: true`, or mode `unknown`/`starting` | `Starting` |
  | mode `responding` (`streaming`, `working`, `thinking`, `running`) | `Responding` |
  | mode `approval` (`waiting_approval`) / `question` (`waiting_input`) | `Approval` / `Question` |
  | mode `background` | `Background` |
  | mode `input` (`idle`) | `Input` |
  | no mode | `Unreported` |
  | any other mode | `Other(mode)`, shown as sent |

  The UI passes `Overlays { paused, archived }` from the shared open set
  (for a launchable provider) and its archive (`Workspace::display_state`).
  Labels, colours and the status badge read it (`ui::state_label`), as does
  the sidebar's clear lifting. Turn timing, finished-turn detection,
  attention notices, child-session settling and delegation read the
  session's typed predicates over the same mode reading (`stopped`,
  `starting`, `working`, `busy`, `mid_turn`, `blocked`, `at_prompt`,
  `at_rest`), since they follow the engine's turn rather than what is
  shown. `Session::mode_str` is left for the one reader that wants the
  wire text: a Workspacer child session reported in the subagent
  vocabulary (`child_agents::ChildAgent::status`), which keeps its own
  strings. Spellings no producer sends were normalized with the rest:
  `done` reads as Input, `tool`/`executing` as Responding, `initializing`
  as Starting.
- **`features::Request`** (about 75 variants) becomes one enum per context
  (`workspace::Request`, `fleet::Request`, …), each with a `run(&Backend)`
  next to its own wire calls. `Command::Request` wraps a `ContextRequest`
  enum of those.

  *Status:* done. `features.rs` is gone: `<context>/requests.rs` holds
  each context's `Request`, its `run` and its `apply`; `requests.rs`
  holds `ContextRequest`, the `Policy` trait (slot key, bus method,
  supersede/queue/keep rules) and the slot machinery.
- **`controller::Worker`** becomes `ControllerLoop`:
  - The run loop, connection and event fan-out stay.
  - `complete()` (one match of about 700 lines) becomes a call to the
    owning context's `apply(completion, &mut slice)`.
  - Terminal management (lines 3198–3782) moves to `sessions/terminal`.
  - Event folding (lines 1965–2240) moves per context.

  *Status:* `controller.rs` keeps the loop, connection, routing and event
  fan-out (about 1,000 lines, from 3,854). A finished request folds through
  `ContextRequest::apply` into its context (`sessions`, `launch`,
  `workspace`, `topology` `requests::apply`), which returns a `FollowUp`
  for what only the loop holds. The other completions are methods in each
  context's `*_controller.rs`: `conversation/conversation_controller.rs`,
  `launch/launch_controller.rs`, `sessions/session_controller.rs`,
  `sessions/terminal_controller.rs` (agent shells), `usage/usage_controller.rs`.
  `Action` lives in `sessions/controls.rs`, `NewSession` in
  `launch/new_session.rs`, `View` in `shell/view.rs`.
- **`model.rs`** splits four ways:
  - the `Session` read model → `sessions/session.rs`, with typed `subagents`,
    `skills`, `approval` and `questions` in place of `Value`;
  - transcript paging → `conversation/transcript.rs`;
  - model naming and alias learning, including the global `ALIAS_VERSIONS`
    `RwLock` → `launch/model_catalog.rs`, owned by the catalog instead of
    a global;
  - the slash menu → `ui/` (composer).

### Hub

- **`runtime::Options`** was a builder, a service locator (about 45
  `Option<Arc<Service>>`) and a handler map. Done (step 18): it is split
  into the `Registrar` and `Services` (see §4).
- **`runtime.rs`** (about 3,200 lines) held the host API, the connection
  handle, the broker and the runtime thread in one file. Split: `runtime.rs`
  keeps `Options`, `Hub` and `Handle`; `runtime/connection.rs` the
  `Connection` and its queued frames; `runtime/broker.rs` the `Core` (peers,
  topic demand, pending calls, launch admission); `runtime/serve.rs` the
  runtime thread's `run`; and each former inline test module is its own file
  under `runtime/`. Code moved unchanged; items the other files reach are
  `pub(super)`.
- **`services/sessions/service.rs`** depended directly on Fleet (wakes,
  manager replacements, the task store, fleet messages, workflow
  artifacts). Done (step 18):
  - the port is `sessions::fleet_hooks::FleetHooks`, owned by Sessions:
    `task_history`, `wakes`, `lineage` (manual admission, manual reparent,
    wake target, tracked send) and `workflow_artifacts`, each optional, plus
    `sender_header`. Fleet implements it in `fleet::hooks`, and
    `Services::fleet_hooks` injects it. `services/layering.rs` fails if a
    Sessions source names a Fleet module again;
  - snapshot enrichment is `sessions::snapshots::SnapshotEnrichers`: Launch's
    `Lifecycle` and then Fleet's `ReplacementState` (which keeps the live
    launch settings a replacement journal would roll back) register as
    `SnapshotEnricher`s in `Services::build`, in that order.
    `Services::local_lookup` (owner lookups for wakes, progress, thresholds,
    the workflow runtime, remote dispatch, HTML cards) applies the same list.
  - Launch no longer depends on Fleet; Fleet depends on Launch (it
    orchestrates Workers by launching them). The spawn coordinator reaches
    Fleet through ports Launch owns in `launch::fleet_hooks`:
    `DispatchAdmission` (owner rows, workflow step claims as a
    `WorkflowClaim`, the Dispatch record a tracked spawn leaves, the
    live-manager check) and `LaunchLineage` (the manager replacement journal:
    resume and lineage admission, remembered children and manager launches,
    and its snapshot enrichment in the lineage walk). Fleet implements them
    in `fleet::hooks` (`WorkflowRuntime`, and `SpawnLineage` over the
    `ReplacementState`), and `Services::build` injects them. The result and
    escalation contracts a launch carries in its instructions moved to
    `launch::result_contracts`; `fleet::worker_results` re-exports them and
    keeps reading the replies. `services/layering.rs` fails if a Launch
    source names a Fleet module again (it also catches `super::fleet` from a
    context's `mod.rs`). Fleet's own uses of Launch stay: workflow artifacts
    read the launch lifecycle, and Fleet uses `launch::dispatch_templates`.
  - Remaining cross-context edge: Sessions still uses Launch's lifecycle
    directly.
- **String-`match` services** (`fn call(&self, method, params)` in sessions,
  stores, work_queue, jobs, terminals, remote_admin) become one typed
  handler per method, with `serde` params structs. This is where most of
  the ~171 `["sessionId"]` index sites disappear.

  *Status (step 19):* `Registrar::typed` registers a handler whose
  parameters parse into a `#[derive(Deserialize)]` struct through
  `runtime::params`, which keeps the bus's old leniency so nothing a caller
  sees changes: non-object parameters read as `{}`, a field marked
  `lenient` reads a wrongly typed value as absent (exactly
  `params["x"].as_str()`), unknown fields are ignored, and validation with a
  caller-visible message stays in the handler. The session service's 22
  methods (`sessions/service/handlers.rs`, after the unchanged
  `params::validate`), saved layouts and sessions (`shell/stores`), the work
  queue, jobs, terminals and remote admin now register one handler per
  method under a kernel `methods::` const. Stores, jobs, terminals and
  remote pairing keep a thin `call(method, params)` as an in-process router
  for tests; nothing on the bus goes through it. Work-queue handlers still
  take their `Value` where a domain parser already validates it
  (`queue.submit`, `queue.setConfig`, `projects.setLink`, `queue.targets`).

  *Status (step 19, second half):* the rest now register one handler per
  method too: the session service's Codex extras, message queue and
  pull-request links (`service/codex.rs`, `queue.rs`, `pull_requests.rs`,
  through the same `handlers::route`), `live_controls` (including
  `sessions.recent/history/forget`), `accounts::profiles`,
  `shell::ui_assets`, `config.*`, `workspace::{git, files, pull_requests}`,
  `fleet::briefs`, plugin management, web push, remote dispatch
  (capabilities, replay, paired targets), nodes, provider relay, file
  watches, diagnose/provider readiness, project groups and the library.
  `runtime::params::present` tells an absent field from an explicit `null`
  where a handler did (`tokenBudget`, `force`, profile `weight`,
  `pluginId`). Raw-parameter checks that ran before any field was read stay
  in front of the typed parse (`git` field spelling, the `fs.*` object
  check, the session `params::validate`). Handlers still take their `Value`
  where a domain parser validates the whole object (`push.subscribe`,
  `agents.dispatchPrepare`, `fleet.selectDispatchModel`, `config.save`,
  `projectGroups.*`, `library.*`, `fs.watch/unwatch`). Thin
  `call(method, params)` routers remain for tests only: `profiles`,
  `files`, `git` and `briefs` (integration tests call them), beside the
  earlier `stores`, `jobs`, `terminals` and remote pairing ones. Fleet's
  replacement journal (launches, pending metadata and signatures, active
  and manual admissions) and the task store's freshness map are keyed by
  `SessionId`. Still keyed by method name: `analytics.summary/recent`
  (the method selects the store query).

  *Status (raw `["sessionId"]` reads):* the hub's production code (comments
  and `#[cfg(test)]` items excluded) went from 107 `["sessionId"]` index
  sites to 34. Session-row reads go through `SessionRow::id_wire` (the
  engine's `session_id`, else the Hub's `sessionId`, which
  `snapshots::compat` stamps alike) or `id_str`, with `is_remote`, `ended`,
  `status` and `cwd` beside them; Fleet's owner rows through
  `task_store::{owner_id, owner_label}` and the replacement journal's
  metadata rows through `SessionRow` too. `sessionSeen.mark` and
  `sessionArchive.set` are `Registrar::typed` handlers (`session_seen::Mark`,
  `session_archive::Set`), the MCP pull request tools parse a `Target`, the
  legacy kept list a `KeptRow`, and every reader of a `launch.spawn` answer
  (jobs, the work queue, MCP `spawn_agent`, remote dispatch) reads a
  `launch::receipt::SpawnReceipt`. What remains is deliberate:
  - Fleet's persisted documents (24): dispatch-record attempts and workflow
    steps in `task_store` (and its `admission`, `remote`), `workflow_runtime`,
    `manager_requests`, `wakes`, remote dispatch's attempt lookups, and the
    replacement journal's load validation. Their `sessionId` is a field of a
    stored record whose file format is the contract; typing them is a typed
    store, not a parameter struct.
  - Writes that build a document from an id the code already holds, and one
    check of a peer's document (8): `snapshots::compat` itself, the spawn
    coordinator's tracking input, replacement metadata and lineage-walk row,
    paired dispatch's input and entry, the booked remote receipt's local
    `sessionId`, and remote dispatch's update validation against the
    record's typed `session_id`.
  - Passthrough (2): MCP `gate_agent` forwards the caller's `sessionId` to
    `sessions.snapshot` on the routed peer unchanged; `mcp/ui.rs` lists the
    argument name a tool requires (not an index).

### Engine

- **`SessionStore`** (about 35 `DashMap`s) splits into:
  - `SessionRegistry`, the only writer of `SessionState`, through named
    methods (it replaces `update_state(FnOnce)`);
  - `PtyHub` (PTY handles, output ring, paste, screen scraping);
  - `ManagedChannels` (the 12 per-capability channels);
  - `AccountUsageCache`.
- **`daemon/api.rs`** splits by resource (`sessions`, `controls`, `pending`,
  `conversation`, `tasks`, `usage`, `streams`). Provider branches move behind
  the `ProviderAdapter` trait.
- **`providers/codex.rs` and `providers/claude_stream.rs`** become folders
  split along their existing sections: translate, requests, client, spawn,
  turns. The Claude context-inventory scanner moves to
  `session/inventory.rs`.
- Done (structural only, old paths re-exported): `session/conversation/`
  (`replay`, `tail`, `rows`, `tasks`), `session/state/` (`hooks`, `pending`,
  `plan`, `subagents`, `capabilities`, `status_line`), `providers/` (`models`,
  `updates`, `usage_acc`, `spawn`) and `providers/codex/extras/` (was
  `codex_extras.rs`; `terminals` split out). Inline tests live in `tests.rs`.

---

## 7. Roadmap (PR-sized and ordered)

Each step must leave the build green on its own. Native leads. Steps in
different phases can run in parallel unless they are marked *after*.

**Phase 0: language**
1. Glossary as `.rivet/context/paradigms/ubiquitous-language.md`, linked
   from `CLAUDE.md`.

**Phase 1: kernel (TUI included)**
2. `crates/workspacer-kernel`, with:
   - the ids `SessionId`, `AgentId`, `PendingRequestId`, `JobId`,
     `HostName`, `ProfileId`;
   - the enums `Provider`, `Transport`, `SessionStatus`;
   - method and event consts generated from `hub-vocabulary.json`, with a
     check test that fails when the two drift.
3. Adopt it in native (`Session`, `NewSession`, `Action`) and in the TUI
   (`types.rs`), using serde-transparent types so the wire is unchanged.
   *Status:* the kernel has `SessionStatus` and `ProjectPath` too, and the TUI
   is done: its app-level maps key on `SessionId`, `ProjectPath` and
   `HostName`, and its wire reads (spawn replies, status lines, the hub
   snapshot head, kept sets, provider rows) are serde structs over kernel
   types. claudemon's `SessionSnapshot.cwd` is a `ProjectPath`. hub-rs reads
   status as a `SessionStatus`: `SessionRow::status` returns one,
   `status_ended` and `ended` (status `ended` or mode `stopped`) replace
   every string compare against `"ended"` on a session row, `compat` stamps
   `SessionStatus::for_mode`, and tombstones and paired-dispatch stand-ins
   write `Ended`, `Starting` and `Running`. Its paths are `ProjectPath`
   where a type holds one: the `briefs.*` `project` parameter, the launch
   journal's `LaunchRecord::cwd`, a fork's source project and cwd, remote
   dispatch's `Directory::path` (the host's directory choices, read by
   readiness and `queue.targets`), its lease and origin `cwd` and the
   receiver's `prepare` `cwd`, saved project links (`localPath`,
   `peerPath`) and their `Resolution`, the `cwd` of every `git.*` and
   `pr.detect`/`pr.forBranch` call, and a project's `ProjectGit::project`
   key. Still text: `SessionRow::cwd` (a borrowed `&str`), `launch.spawn`'s
   raw `cwd` parameter, the library, the work queue's `Item`/`Request`
   paths and the project registry, which is the untyped `config.projects`
   document (typing it means typing config). Native holds a session's `cwd`, the navigation and registry
   projects and project links as `ProjectPath` (a project group's mark is a
   `ProjectMark` seeded by `Group::hue_key`, never a `group:<id>` path), and
   the hub's `status` as `Session::session_status: Option<SessionStatus>`
   beside the mode, never folded into it; `Session::display_state` composes
   the Display state from them (see §6, Native).
4. Adopt it in hub-rs at the boundaries (`Caller`, snapshot keys) and in
   claudemon (`SessionState.provider`, `transport`).

**Phase 2: cheap native renames**
5. `harness.rs` → `dev/fixture_hub.rs`; `harness_binaries.rs` → `launch/provider_cli.rs`; `host/` → `embedded/`.
6. Disambiguate the colliding names:
   - `Worker` → `ControllerLoop`;
   - `updates::Handoff` → `InstallerHelper`;
   - `model::Limits` → `UsageWindows`;
   - `hosts::Limits` → `QueueLimits`;
   - `controller::Card` → `PendingRequestId`;
   - the six `Receipt` types, each named for what it acknowledges.
7. UI copy: agent → session wherever the row or entity is meant (§2).
   Config keys under `agents.*` in `config.yaml` stay; renaming them would
   need a migration and buys nothing.

**Phase 3: native folders, ACL and god objects** (§4, §6)
8. Move modules into the context folders, one context per PR.
9. Create `wire/`: move all `parse(&Value)` and method strings into it, and
   add a test that fails if `ui/` uses `serde_json`.
10. Split `model.rs`.
11. Split `View` into slices, then convert `requests` to typed slots.
12. Split `features::Request` per context.
13. Give `complete()` per-context `apply`.

**Phase 4: bus cleanup** (§5)
14. Delete the 48 Electron-only methods from §5b and the code only they
    reach. Do it first in Phase 4: it shrinks what the renames touch.
15. Add the `Registrar`: namespace ownership plus a panic on duplicate
    registration.
16. Apply the §5a renames, one namespace per PR, updating every in-tree
    caller. Regenerate `hub-vocabulary.json` and the kernel consts.
    Sessions, Fleet and Launch (with their events) are done (§5a).

**Phase 5: hub contexts and god objects**
17. Move `services/*` into context folders, one context per PR.
18. Split `Options` into `Registrar` and `Services`; add `FleetHooks` and
    `SnapshotEnricher`. Done.
19. Convert the string-`match` services to typed per-method handlers.
    Done (see §6 for the `Value` handlers and test routers that remain).
20. Add a typed `SessionSnapshot` view over the session-row map, then
    replace the storage. The view (`SessionRow`, rows keyed by `SessionId`)
    and its contract test are done; the storage is still `Value`.

**Phase 6: engine**
21. Separate the `SessionSnapshot` DTO from `SessionState`, and add
    `contracts/session-snapshot.schema.json` with contract tests in all
    three crates.
22. Add the `ProviderAdapter` trait. Port the providers one at a time, in
    this order: `pi`, `opencode`, `copilot`, `antigravity`, `claude_stream`,
    `codex`.
23. Split `SessionStore` and `daemon/api.rs`; retire `update_state(FnOnce)`.
24. Split `codex.rs` and `claude_stream.rs` into folders.

---

## 8. Guardrails, so the language does not drift back

- **The glossary is the reference in review.** A new type, method or UI
  string that uses an *avoid* term needs a reason.
- **Tests that enforce the boundaries:**
  - `ui/` does not use `serde_json`;
  - every registered method's namespace belongs to its context;
  - no duplicate registration;
  - every vocabulary entry has a handler, and every handler has an entry;
  - no `desktop.*` namespace;
  - provider string literals stay out of `claudemon/src/daemon` and
    `session/store.rs`.
- **Rivet context docs per context.** Add a `context:` tag matching §3 so
  `rivet.context-recommend` groups them.

---

## 9. Decisions

| # | Question | Decision |
|---|---|---|
| 1 | Session vs agent | **Session** everywhere for the entity: code, bus and UI copy. "Agent" only for the AI actor. |
| 2 | Host vs node | **Not the same mechanism, one vocabulary.** *Host* is the umbrella term. A Host is local, a **Peer** (its own Hub, federated) or a **Node** (no Hub, attaches to ours as a provider, power controlled by us). `nodes.*` keeps its name; "worker node" and `brain` go. Native shows no Nodes today: the TUI and phone client do. Showing them in the native Hosts view is a later feature, not part of this plan. |
| 3 | Keep old bus names? | **No aliases.** Rename with all in-tree callers in one PR. Delete all 48 Electron-only methods (§5b); those features are dropped, not ported. Exceptions: hub-to-hub methods, MCP tool names, plugin API. |
| 4 | Kernel crate | **Its own crate**, `crates/workspacer-kernel`. It cannot live in hub-rs: claudemon sits below hub-rs, and the TUI must not link hub-rs. |
| 5 | TUI | **Early.** It adopts the kernel in Phase 1, together with native. |
| — | God objects | **In scope** (§6). |
