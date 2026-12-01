---
title: Ubiquitous language (glossary)
tags: [glossary, naming, ddd, domain-model, kernel]
related_paths:
  - "docs/architecture/domain-model.md"
  - "crates/workspacer-kernel/src/lib.rs"
  - "crates/workspacer-kernel/src/ids.rs"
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
for the core terms (`SessionId`, `Provider`, `Transport`, `SessionMode`, the
bus method consts) live in `crates/workspacer-kernel`.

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
| **Event** | A published fact (`namespace.pastTense`, e.g. `sessions.stateChanged`). | snake_case `agent.state_changed` (now `sessions.stateChanged`); singular/plural mismatch with methods |
| **Snapshot** | The Hub's published, client-facing projection of a Session. A wire type, not the engine's internal state. In hub-rs a stored row is read through `sessions::row::SessionRow`, never `row["…"]`. | |

### Session lifecycle and interaction

| Canonical term | Meaning | Avoid |
|---|---|---|
| **Session status** | `Starting`, `Idle` (engine `Input`), `Responding`, `AwaitingApproval`, `AwaitingAnswer`, `Stopped`, plus the hub overlays `Paused` (stopped and in the open set) and `Archived`. One enum in the kernel. | `state: String`, `mode` (keep `SessionMode` inside the engine only) |
| **Spawn** | Create a new Session (`launch.spawn`). | `create`, `start`, `launch` for the act |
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
| **Project group** | A named set of Projects. | `group` alone |
| **Project link** | The same Project on different Hosts (`projectLinks.*`). | `projects.*` for links (renamed) |
| **Worktree** | A git worktree created for a Session. | |
| **Host** | Any machine that can run Sessions for this Hub. The umbrella term in UI and prose. A Host is `local`, a Peer or a Node. | `machine` (except for power: `machine.power`) |
| **Peer** | A Host with **its own Hub**, linked by federation (`federation.*`, `hub:<peer>/…`). Symmetric: it has its own clients, sessions and owner. | |
| **Node** | A Host **without its own Hub**. It runs an engine that attaches to *this* Hub as a capability provider (`provider_relay`), and this Hub supervises it and controls its power (`nodes.wake/sleep`, Fly machines). | `worker`, `worker node`, `brain` |
| **Pairing** | Granting a remote client (phone, web) a token. | |
| **Layout** / **Layout preset** | The live window arrangement (`layout.*`) / a saved one (`layoutPresets.*`). | `sessions.list/save/load/delete` and `layouts.*` for presets (renamed) |
| **Workspace** | The native window only. | |

## In code today

- The kernel's `SessionMode` mirrors the engine's wire values
  (`unknown`, `input`, `responding`, `approval`, `question`, `stopped`). The
  client-facing **Session status** enum, with the hub overlays `Paused` and
  `Archived`, is still to come; until then derive status from `SessionMode`
  plus the hub's open and archive sets.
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
  the session feed is `sessions.snapshot`, `sessions.stateChanged`,
  `sessions.statusline` and `sessions.conversation.<id>`. Saved presets are
  `layoutPresets.*`, profiles `profiles.*`, the workflow runtime
  `workflows.request`, briefs `briefs.*`, project links `projectLinks.*`,
  a host's resources `hosts.resources`, and in-app notices
  `notifications.posted`. No `desktop.*` name remains (a kernel test checks).
  Only the hub-to-hub `agents.dispatchPrepare`/`agents.dispatchReplay`,
  `fleet.dispatch*` and `agent.dispatch.*` keep the old names; renaming them
  needs a bump of the hub protocol (`protocol::HUB_PROTOCOL`).
