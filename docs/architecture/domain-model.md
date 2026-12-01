# Domain Model: Language, Contexts and Split Plan

Status: **proposal**, for discussion. Scope: the native app (`apps/native`)
and the code it ships with and talks to: the hub (`services/hub-rs`), the
session engine (`services/claudemon`) and the wire contracts (`contracts/`,
`services/hub-rs/assets/hub-vocabulary.json`). The Electron app is out of
scope. The `/app` web client and the TUI matter only as other bus callers,
which is why the bus renames below keep their aliases.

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
| **One name, many concepts** | **queue:** session message queue (`sessions.queue*`) vs host work queue (`queue.*`). **worker:** a child session (`progress.rs`, `fleet_review.rs`) vs a remote machine (`nodes/`, `provider_relay/`) vs the native controller's reducer (`controller.rs:859`). **harness:** provider CLI (`harness_binaries.rs`) vs fake dev hub (`native/src/harness.rs`). **host:** the embedded backend owner (`native/src/host.rs`) vs a machine (`hosts.rs`). **window:** context window, usage window, `ConversationWindow`, UI window. **task:** plan step, background task, dispatch record (`TaskStore`), manager-request receipt. **engine:** claudemon, `LaunchEngine`, `keep_warm::Engine`. **Card / Receipt / Limits / Handoff:** each has 2–6 unrelated types. |
| **Same method under two names** | `config.save` / `desktop.saveConfig`, `claude.profiles.*` / `desktop.claudeProfiles*`, `claude.listModels` / `providers.listModels`, `agents.list` / `sessions.snapshots`, `fleetWorkflows.request` / `desktop.fleetWorkflowRequest`. |
| **`sessions.*` is a homonym** | `sessions.list/load/save/delete` (`hub-rs services/stores.rs:98`) manage saved *layout presets*, not sessions. Five modules register `sessions.*` methods. |
| **`desktop.*` is a junk drawer** | 37 methods named after the Electron caller rather than a domain: pricing, profiles, worktrees, briefs, fleet review, manager requests, config, diagnostics. |
| **No types for identity** | No `SessionId`/`HostName`/`ProfileId`. Hub-rs has about 171 `["sessionId"]` index sites. Session rows are `BTreeMap<String, Value>` (`runtime.rs:109`). Native `Session` has `state`, `provider` and `transport` as `String`. |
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
dedicated rename PRs listed in §6.

### Core

| Canonical term | Meaning | Avoid / migrate from |
|---|---|---|
| **Session** | One conversation run by one Provider CLI, identified by a `SessionId`. The entity everything hangs off. | `agent` as a noun for the entity, `thread` (Codex's name, keep only in the Codex adapter), `rollout` (Codex's on-disk log) |
| **Agent** | The AI doing the work *inside* a Session. Use in prose and the UI ("the agent is responding"), never as an identifier type. | `agentId` meaning a session id |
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
| **Session status** | `Starting`, `Idle` (engine `Input`), `Responding`, `AwaitingApproval`, `AwaitingAnswer`, `Stopped`, plus the hub overlays `Paused` (stopped and in the open set) and `Archived`. One enum in the kernel. | `state: String`, `mode` (keep `SessionMode` inside the engine only) |
| **Spawn** | Create a new Session (`agents.spawn`). | `create`, `start`, `launch` for the act |
| **Launch** | The UI flow and parameters that assemble a Spawn (provider, model, effort, permission, host). | |
| **Resume** | Restart a Stopped Session. | `open` for this |
| **Pending request** | What blocks a Session on a person: an **Approval** (tool permission), a **Question**, or an **Elicitation** (MCP server form). Identified by `PendingRequestId`. | `card` outside UI code; `type Card = Option<String>` |
| **Message** / **Message queue** | Text sent to a Session. The Hub holds the per-Session **Message queue** until the turn ends. | bare `queue` |
| **Turn** | One user message plus the agent's response, up to stop. | |
| **Conversation** | The Session's item timeline as the engine captures it (`ConversationItem`). | `transcript` for the timeline |
| **Transcript** | The provider's own on-disk log (Claude JSONL) that the engine reads. In native, the bounded rendered list stays `Transcript`, inside `conversation/`. | |
| **Plan** | The agent's to-do list; made of **Steps**. | `task list`, `tasks` |
| **Background task** | Work the provider reports running beside a turn (shell, async agent, teammate). | |
| **Subagent** | A *provider-native* sub-agent inside one Session (Claude Task, Codex collab). Has an `AgentId` inside its Session. | `child` |
| **Child session** | A *Hub* Session spawned by another Session (`parentSessionId`). | `worker` (except under Fleet), `owner`/`caller` session spellings |
| **Handoff** | Continue a Session with another Provider. | `updates::Handoff` (rename to `InstallerHelper`) |
| **Compaction** | The provider summarising a conversation out of its context. | |
| **Context window** | Token capacity of a model and its current fill. | bare `window` |

### Fleet, scheduling, usage, accounts

| Canonical term | Meaning | Avoid |
|---|---|---|
| **Fleet Manager** | A Session in the manager role (`isWakeTarget` on the wire). A parent is not automatically a manager. | `lead`, `orchestrator`, `supervisor` (keep that for process supervision) |
| **Worker** | A Child session dispatched by a Fleet Manager. Only this. | worker for machines; the native controller's `Worker` struct |
| **Dispatch** | A Fleet Manager handing work to a Worker; **Dispatch record** is its history. | `TaskStore`, `taskId` for this |
| **Wake** | The Hub nudging a Fleet Manager when watched Workers change. | |
| **Manager replacement** | Succession of a Fleet Manager role to a new Session. | handoff for this |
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
| **Project group** | A named set of Projects. | `group` alone |
| **Project link** | The same Project on different Hosts. | `projects.*` for links (rename to `projectLinks.*`) |
| **Worktree** | A git worktree created for a Session. | |
| **Host** | A machine running a Hub that this Hub can see, `local` or a Peer. | `machine`, `node` (see open question 2) |
| **Peer** | Another Hub linked by federation. | |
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
| 2 | **Sessions** | live roster, Snapshots, live controls, Message queue, terminals, Pending-request decisions, open/seen/archive/kept sets | — | `sessions*`, `live_controls`, `live_streams`, `message_queue`, `terminals`, `snapshots`, `roster`, `agent_ops`, `session_open/seen/archive`, `kept_sessions`, `discovery`, `uploads`, `image_preview`, `external_claudemon` | `model::Session`, `controller::Action`, `session_controls`, `queue`, `terminal`, `child_agents`, `background_tasks`, `codex_extras`, `provider_status`, `elicitation`, `questions`, `history` | `sessions.*` (absorbs `agents.*` controls and provider-agnostic `claude.*`) |
| 3 | **Conversation** (native-side read model) | timeline paging, rows, tool previews, diffs, plan, links | `session/conversation.rs`, `transcript.rs` | `live_streams` (feeds) | `model::{Item,Transcript,Row}`, `transcript`, `plan`, `diff`, `tool_preview`, `links`, `document`, `path_detect`, `reading`, `quotes`, `timing` | `sessions.conversation*` (read side of Sessions) |
| 4 | **Launch** | Spawn plan, lifecycle until ready, Provider CLIs, model catalog, launch instructions, Handoff | `daemon/spawn.rs`, `harness_bin.rs` | `agent_spawn`, `spawn_plan`, `agent_lifecycle`, `session_facade`, `launch_instructions`, `harness_binaries`, `dispatch_templates`, `models` | `launch`, `controller::NewSession`, `handoff`, `harness_binaries`, model naming in `model.rs` | `launch.*` (`spawn`, `fork`, `handoff*`, `models`, `providers.*`) |
| 5 | **Fleet** | Fleet Manager, Workers, Wakes, progress, thresholds, worker results, review, Dispatch records, Manager replacement, briefs, Workflows | — | `wakes`, `progress`, `thresholds`, `fleet_messages`, `worker_results`, `fleet_review`, `manager_replacements`, `manager_requests`, `task_store`, `briefs`, `workflows`, `workflow_runtime`, `workflow_artifacts`, `desktop_workflows` | `transcript::Fleet*`, fleet roster in `controller`, `navigation` lineage | `fleet.*`, `workflows.*`, `briefs.*` |
| 6 | **Scheduling** | Jobs and Runs, Work queue, placement | — | `jobs`, `work_queue` (minus project links), `host_resources` | `jobs`, work-queue half of `hosts` | `jobs.*`, `workQueue.*` |
| 7 | **Usage & Routing** | Usage windows, pricing, analytics, routing policy, limits, keep-warm | `session/usage*.rs`, `account_usage.rs`, `pricing.rs`, `prompt_cache.rs` | `routing`, `limits`, `usage_prefs`, `pricing`, `analytics`, `keep_warm`, `thresholds`? | `usage`, `model::{Limits,PromptCache,ContextUsage}` | `usage.*`, `routing.*`, `pricing.*`, `analytics.*` |
| 8 | **Accounts** | Profiles, Accounts, login | — | `profiles`, `profile_accounts`, `account_setup` | (settings views) | `profiles.*` |
| 9 | **Workspace** | Projects, groups, links, files, git, worktrees, pull requests, search, library | `worktree_admission.rs` | `files`, `filewatch`, `git`, `worktrees`, `pull_requests`, `project_groups`, project links from `work_queue`, `search`, `library*`, `paths` | `projects`, `project_groups`, `project_links`, `pull_requests` | `projects.*`, `projectGroups.*`, `projectLinks.*`, `fs.*`, `git.*`, `worktrees.*`, `pr.*`, `library.*` |
| 10 | **Topology** | Hosts, Peers, nodes, pairing and remote access, push, machine power, quiescence | — | `nodes`, `machine_power`, `quiescence`, `host_status`, `host_chores`, `remote_admin`, `remote_dispatch`, `push`, `federation`, `provider_relay` | `hosts` (host half), `remote`, `host/` (embedded backend) | `hosts.*`, `federation.*`, `remote.*`, `push.*`, `machine.*` |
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

`crates/workspacer-kernel` (or `services/kernel`) has no I/O and depends only on serde:

- **Ids:** `SessionId`, `AgentId` (subagent within a session),
  `PendingRequestId`, `JobId`, `HostName`, `ProfileId`, `ProjectPath`.
  `#[serde(transparent)]` newtypes, so the wire does not change.
- **Enums:** `Provider` (with `Unknown(String)` so newer hubs still parse),
  `Transport`, `SessionStatus`.
- **Consts:** method and event name consts generated from
  `hub-vocabulary.json`, so a method string is written once.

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

Controller changes:

- **`View`** becomes a struct of per-context slices: `SessionsState`,
  `ConversationState`, `LaunchState`, `FleetState`, `UsageState`,
  `WorkspaceState`, `TopologyState`, `ShellState`. Views take the slice
  they render.
- **`features::Request`** (about 75 variants) splits into one request enum
  per context, each with its own `run` against `wire::`.
- **`View.requests: BTreeMap<&str, RequestState>`** becomes typed fields in
  each slice, removing the 65 string-key lookups.
- **`Worker`** becomes `ControllerLoop`. `complete()` dispatches to
  `sessions::handle`, `launch::handle`, and so on.
- **`may_call("claude.compact")`** becomes `view.may(Capability::Compact)`
  using the kernel consts.

### Hub (`services/hub-rs/src/services`)

Group the about 90 flat modules into context folders, matching the table in §3:

```
services/
  sessions/   launch/   fleet/   scheduling/   usage/   accounts/
  workspace/  topology/ shell/   platform/ (config, paths, atomic_persist, owned_process, state_paths)
```

Each context exposes one `install(&mut Registrar)`. The `Registrar` is a thin
wrapper over `Options::handler` and:

- **rejects** a method outside the context's namespace list;
- **panics** on duplicate registration. Today `Options::handler` silently
  replaces a handler (`runtime.rs:251`);
- registers deprecated aliases explicitly, as `alias("desktop.saveConfig" → "config.save")`,
  so the vocabulary file can mark them.

Session rows move from `BTreeMap<String, Value>` to a typed `SessionSnapshot`.
Do this incrementally: start with a typed view over the `Value`, holding
`id`, `status`, `provider`, `parent` and `cwd`, before replacing the storage.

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

## 5. Bus namespace migration

Renames are additive: register the new name, keep the old as an alias marked
`deprecated` in `hub-vocabulary.json`, and switch native first. The `/app`
web client, TUI and phone move later. Remove an alias only when no client in
the tree calls it.

| Today | Target | Note |
|---|---|---|
| `agents.sendMessage/rename/close/review/setGoal/clearGoal/…` | `sessions.*` | parameter is already `sessionId` |
| `claude.approve/answer/signal/compact/revert/rewindFiles/setModel/setEffort/setPermissionMode/setFastMode/mcpReconnect/gate` | `sessions.*` | provider-agnostic; keep `claude.*` only for real Claude-only features |
| `agents.spawn/fork`, `claude.handoff*Brief` | `launch.*` | |
| `claude.listModels`, `providers.listModels/checkAll` | `launch.models`, `launch.providers` | collapses a duplicate |
| `sessions.list/load/save/delete` (presets) | `layoutPresets.*` | frees `sessions.list` |
| `layouts.*` | `layoutPresets.*` | merge with the above |
| `claude.profiles.*`, `desktop.claudeProfiles*` | `profiles.*` | collapses a duplicate |
| `desktop.saveConfig` | `config.save` | duplicate |
| `desktop.worktree*` | `worktrees.*` | |
| `desktop.pricing*` | `pricing.*` | |
| `desktop.fleetReview*`, `desktop.managerReplacement`, `desktop.managerRequest*`, `desktop.dispatchHistoryRead`, `desktop.taskInspector*`, `desktop.fleetWorkflowRequest`, `fleetWorkflows.request` | `fleet.*` / `workflows.*` | |
| `desktop.loadBriefBoard/moveBriefCard`, `brief.*` | `briefs.*` | |
| `queue.*` | `workQueue.*` | disambiguates from the message queue |
| `projects.*` (links, in `work_queue.rs`) | `projectLinks.*` | |
| events `agent.*`, `agent.state_changed`, `projects.linksChanged` | `sessions.*`, `sessions.stateChanged`, `projectLinks.changed` | events must follow the method namespace |
| MCP tool names (`adopt_workers` → `agents.reparent`) | keep the tool names, map them to the new methods | MCP names are a contract with agents; rename separately, if at all |

---

## 6. Roadmap (PR-sized and ordered)

Each step must leave the build green on its own and change no behaviour
unless stated. Native leads, because only native has to move fast.

**Phase 0: language (this doc)**
1. Agree the glossary and the open questions below.
2. Add `.rivet/context/paradigms/ubiquitous-language.md` (glossary only),
   link it from `CLAUDE.md`, and make it the review reference.

**Phase 1: cheap native renames (mechanical)**
3. `harness.rs` → `dev/fixture_hub.rs`; `harness_binaries.rs` → `launch/provider_cli.rs`.
4. `host.rs`/`host/` → `embedded/`; `controller::Worker` → `ControllerLoop`; `Worker.jobs` → `in_flight`.
5. Disambiguate collisions: `updates::Handoff` → `InstallerHelper`,
   `hosts::Limits` → `QueueLimits`, `model::Limits` → `UsageWindows`,
   `controller::Card` → `PendingRequestId`, the six `Receipt`s named by what
   they receipt.

**Phase 2: shared kernel**
6. Create `workspacer-kernel` with `SessionId`, `Provider`, `Transport`,
   `SessionStatus`, and adopt it in native `Session`, `NewSession` and
   `Action`. Serde-transparent, so the wire is unchanged.
7. Generate method/event consts from `hub-vocabulary.json`, and replace the
   string literals in native.

**Phase 3: native context folders and ACL**
8. Move modules into the §4 folders. Each move is its own PR, with
   `pub use` shims for one release if needed.
9. Carve `model.rs` into `sessions/session.rs`, `conversation/transcript.rs`
   and `launch/model_catalog.rs`.
10. Create `wire/`, and move every `parse(&Value)` and method string there.
    Add a test (like the existing `tokens.rs` literal check) that fails if
    `ui/` mentions `serde_json`.

**Phase 4: native controller split**
11. Split `View` into per-context slices.
12. Split `features::Request` per context.
13. Replace the `requests` string map with typed slots.
14. Give `complete()` per-context handlers.

**Phase 5: hub contexts and namespaces**
15. Add the `Registrar` with the duplicate-method panic and namespace check,
    without moving anything yet.
16. Move `services/*` into context folders, one context per PR.
17. Add the new method names with aliases (§5); move native to them;
    regenerate `hub-vocabulary.json` with a `deprecated` marker.
18. Add a typed `SessionSnapshot` view over the session-row map.

**Phase 6: engine**
19. Add the `SessionSnapshot` DTO and `contracts/session-snapshot.schema.json`,
    with contract tests in claudemon, hub-rs and native.
20. Add the `ProviderAdapter` trait; port one provider at a time, starting
    with the smallest (`pi`, `opencode`), then `copilot`, `antigravity`,
    `claude_stream`, `codex`.
21. Split `SessionStore`, and retire `update_state(FnOnce)` in favour of named
    methods.

Phases 1–4 are native-only and can run in parallel with 5–6.

---

## 7. Guardrails, so the language does not drift back

- **The glossary is the reference in review.** A new type or method that
  uses an *avoid* term needs a reason.
- **Tests that enforce the boundaries:**
  - `ui/` does not use `serde_json`;
  - every registered method's namespace belongs to its context;
  - no duplicate registration;
  - every vocabulary entry has a handler;
  - provider string literals stay out of `claudemon/src/daemon` and
    `session/store.rs`.
- **Rivet context docs per context.** Several already exist (`fleet-manager`,
  `session-lifecycle`, `usage-accounting`, …). Add a `context:` tag that
  matches §3 so `rivet.context-recommend` groups them.

---

## 8. Open questions (decisions for the owner)

1. **Session vs agent in the product UI.** The plan uses *Session* for the
   entity and *Agent* for the AI. If the UI says "agents" everywhere, we can
   keep that word in user-facing text only. Is that acceptable?
2. **Host vs node.** `nodes.*` (the external worker-node registry) and Hosts
   (the local hub plus peers) look like the same concept seen from two
   features. Merge them under *Host*, or keep *Node* as "a Host that only
   runs work and has no UI"?
3. **Rename bus methods, or only the code?** §5 is additive and aliased.
   The cheaper option is to rename only Rust types and modules, and freeze
   the bus vocabulary until Electron and `/app` are gone.
4. **Kernel crate.** Is a new workspace crate OK, or should the kernel live
   in `services/hub-rs` and claudemon depend on it?
5. **TUI.** Should it adopt the kernel in Phase 2, or stay on its own types
   until later?
