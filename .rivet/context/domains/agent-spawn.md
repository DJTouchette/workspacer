---
title: Agent spawning and ordinary-agent collaboration
tags: [spawn, agents, providers, ipc, hub-bus, federation, skills, facade]
related_paths:
  - "services/hub-rs/src/services/launch/launch_instructions.rs"
  - "services/hub/cmd/brain/handlers.go"
  - "services/hub/cmd/brain/agent_collaboration_skills.go"
owner: Damien Touchette
last_reviewed: 2026-12-05
---

# Agent spawning and ordinary-agent collaboration

## Current contract

Electron IPC (`claude:spawn`) and the hub method `launch.spawn` both launch the
same provider families. Desktop entry points converge on `claudeSpawn.ts` and
`managedSpawn.ts`; standalone and native hosts use the owned Rust implementation
in `services/hub-rs/src/services/{spawn_plan,agent_spawn,agent_lifecycle}.rs`.
Remaining Go `handlers.go` is migration reference. Keep provider, transport,
model, profile, MCP, first-message and parent metadata consistent across owners.

Authenticated spawned sessions receive ambient Workspacer tools and the tools of
every enabled plugin. `toolScope`, plugin-tool selections, profile grants,
`fleetFullAccess`, project `yolo` and related legacy grant fields remain
parse-compatible where required but do not narrow or widen the session facade.
The provider's native permission mode is provider configuration, not a
Workspacer filesystem or plugin grant.

The desktop and headless launchers verify the exact MCP facade health before
minting and injecting a lifecycle-bound identity bearer. Desktop managed
launch waits for facade readiness. A configured Rust facade must be verified
before launch; an explicitly disabled facade remains a supported mode without
credentials. The retiring Go implementation omitted an unavailable configured
facade and continued; that is not the current Rust policy. Do not describe an
omitted bearer as a narrower tool tier. The bearer records session identity/role for provenance and parent
routing; it is not a directory allowlist. It is revoked after the session ends,
with duplicate stopped observations retrying a failed persistent revocation.

## Per-session agent skills (ordinary and manager)

Workspacer's own skills ship as two Claude-Code-layout plugins generated from
`services/hub-rs/assets/skills` (membership and instruction phrases in
`assets/skills/plugins.json`): `workspacer` (spawn-agent, project-brief,
scheduled-jobs, workspacer-response-cards) for ordinary agents and
`workspacer-fleet` (standup, checkpoint, handoff, response cards) for Fleet
Managers. `scripts/generate-rust-launch-assets.py` bundles them, with the Fleet
Manager doctrine from `services/hub-rs/assets/manager-doctrine.md`, into
`services/hub-rs/assets/launch-instructions.json`; `make check-hub-rust-assets`
fails when the bundle is stale.

Each launch writes the bundle once to a content-addressed
`~/.workspacer/agent-skills/<version>/` (atomic, symlink-refusing, restores
altered files) and hands its role's plugin to THAT session only:

- Claude (PTY and stream): `--plugin-dir <plugin>`; skills appear as
  `workspacer:<skill>` and the init frame lists `workspacer@inline`.
- Codex on an app-server (headless and non-Windows hybrid): claudemon
  `skill_roots` → `skills/extraRoots/set` sent right after `initialize`
  (string RPC id `workspacer-skill-roots`). The setting is server-wide, so the
  hybrid TUI attaching over `--remote` sees it too.
- Antigravity (`agy acp`): claudemon `skill_roots` → app-owned wrapper dir
  passed via `--add-dir` with `.agents/skills.json`, surfacing role skills
  natively alongside `_meta.antigravity.systemPrompt.append` and HTTP MCP.
- Copilot, OpenCode and Codex's PTY-only rollout path: an instruction line
  naming each SKILL.md. Copilot managers additionally keep the personal
  `~/.copilot/skills` install (`managerSkills.ts`) for slash commands.

Every launch also carries one instruction line naming the skills and their
directory, which doubles as the fallback when a plugin does not load (managed
policy, `--safe-mode`, an older CLI, a failed `extraRoots/set`). Nothing is
written into the project or a harness discovery root, so managers never
discover ordinary skills (or the reverse). Strict mode (used by the dropped
manager replacement) fails rather than come up without /checkpoint and /handoff. Pi
gets nothing. Twins: `agentSkillPlugins.ts` and `launch_instructions.rs`
(the latter reached through `session_facade::prepare`, after facade readiness).

Migration cleanup removes byte-identical copies older builds wrote into the
project (`.claude/skills`, `.agents/skills`, `.workspacer/skills/<hash>/`) and,
desktop only, personal `~/.claude/skills` / `$CODEX_HOME/skills`
standup/checkpoint/handoff dirs recognized by their "Workspacer Fleet Manager"
frontmatter (older builds wrote older text, so not byte-matched).

Verified CLI behaviour (Claude 2.1.286, Codex 0.159.0): Codex ignores `-c`
overrides for `plugins.*` and `marketplaces.*` (plugins need a persistent
install + config.toml), and `skills.config` does not add roots — only the
app-server's `skills/extraRoots/set` is per session. An app-server client's
`$skill` text is not expanded (that needs an explicit `skill` input item); the
listing in context is what agents get. `scripts/check-agent-skill-discovery.py`
proves both CLIs against a mock API.

## Completion routing

Child completion, blocker and meaningful-progress wakes route to the direct
parent session. A regular parent does not masquerade as a Fleet Manager.
Workflow lineage remains manager-specific; ordinary parent wakes are
collaboration events and do not create manager inbox requests. (Nothing creates
inbox requests any more: capture went with the Electron composer; the MCP inbox
tools still serve stored ones.)

## Spawn invariants

- Modern spawn entry points carry a supplied first message in the spawn
  request and expose whether it was queued before responding. Preserve that
  acknowledgement. Some existing callers, including jobs and TUI handoff, still
  spawn then send; document those callers separately rather than promising
  atomic delivery for every flow.
- Preserve label, parent, role, hub and workflow metadata across pending launch
  and live adoption; check the selected launcher's pre-registration order.
- Resolve provider transport/model/context values before launch and preserve
  them through federation.
- Desktop launchers validate cwd before publishing a session; daemon admission
  must also reject an unusable runtime cwd. Headless normalization alone is
  not a filesystem existence check. Authenticated
  callers may choose any absolute host directory; Workspacer does not confine it
  to live agent roots.
- `targetHub` uses the peer's exact remote cwd and skips local worktree creation.
- Plugin launch callbacks stay bound to the exact pending owner-authorized spawn
  so one plugin cannot attach output to another launch.
- A spawn launches exactly the provider and model it names, or the provider's
  configured default; nothing picks a model for it. Limit-aware routing (the
  routing matrix, `routing.select`, automatic role routing and per-directory
  model ceilings) was removed on 2026-12-06, and its bus methods answer as
  retired (`contracts/backend-capabilities.json` `droppedMethods`).

## Suggested prompts (`--prompt-suggestions`)

Off unless `sessions.promptSuggestions` is exactly `true` (native: Settings >
Chat > "Suggest the next prompt"). The CLI itself predicts the user's next
prompt after a turn; Workspacer only asks for it and shows it.

- **Hub** (`launch/spawn_plan.rs`): adds `--prompt-suggestions true` to a Claude
  stream launch the user types into. Never for managers, dispatched children or
  the assistant: each suggestion is an extra request on the session's own model
  and nobody would see theirs.
- **Engine** (`claude_stream/driver.rs` `drop_unsupported_suggestions`): takes
  the flag out again for a CLI older than 2.1.321 or of unknown version. An
  older one refuses to start on an unknown flag, or bills extra requests. Forks
  made by an ask never carry it.
- The CLI's `prompt_suggestion` frame arrives a moment **after** `result`, and
  often not at all. It becomes the row's `promptSuggestion {id, text}` only while
  the session waits for input; a new message or turn clears it.
- **Native** (`ui/sessions/suggestions.rs`): the empty composer's placeholder.
  Tab inserts it, typing settles it, nothing sends it. Settings shows how many
  were used; the counts live in this device's settings, without the words.

## Resume pre-warm (`launch.prewarm`)

Off unless `sessions.prewarmResume` is exactly `true` (native: Settings >
Background > "Pre-warm paused sessions"). Opening a paused Claude stream
session to resume, or focusing its composer, asks the hub to start the
`--resume` CLI with no message, so the boot is off the first message's path.

- **Native** (`apps/native/src/ui/sessions/kept.rs` `prewarm_wanted`,
  `sync_prewarm`; controller `apps/native/src/launch/prewarm.rs`): one call
  out at a time, settling to the session wanted last. Another selection,
  another screen, or the session no longer paused discards it. Never for
  PTY, linked-machine (`hub:` keys), Lookout or non-Claude sessions, nor while
  a launch is out. The resume sends the same `resume_request` with its text,
  so its parameters match.
- **Hub** (`services/hub-rs/src/services/launch/agent_lifecycle/prewarm.rs`):
  one per client, a client being a hub bus connection (the caller's
  `connection_id`): a client's next pre-warm replaces only its own, and its
  `cancel` discards only its own. That separates app instances, TUI and
  remote clients, not windows: the native app has one bus connection per
  process, shared by all its windows. A provider relay forwards each
  upstream caller's calls on a local connection of its own (closed when
  that caller disconnects, or after 60 s without a call, but kept for
  `PREWARM_TTL` after its last `launch.prewarm` that is not a cancel:
  `provider_relay` `keep_until`/`retained`; at its 128-caller cap such a
  connection is evicted last). A connection's pre-warms are discarded when
  it closes: the broker's `disconnect` records the close synchronously
  (`Lifecycle::connection_closed`, the last `MAX_CLOSED` (1024) ids) and,
  if it held one, spawns `discard_prewarms_of`. A pre-warm whose
  connection closed while it was on its way (waiting on the engine
  inventory) is skipped (`reason: "closed"`) when it would become pending,
  and one that started is discarded as it lands. A reconnected client has
  a new id: a `cancel` naming a session takes another client's pre-warm of
  it only when that client's connection has closed (normally its close
  already discarded it); a live client's pre-warm is never taken by
  another's cancel (client A's stale cancel after B's pre-warm of the same
  session replaced A's is a no-op). One per session (a
  pre-warm of a session another client holds takes it over), and at most
  `MAX_PREWARMS` (3) in all, the oldest going first. Any client's launch
  adopts it.
  Refused (`launch-in-flight`) while a launch holds the operations lock, and
  refused for a live or Preparing/Running record. It prepares the plan
  (credential, MCP config) under a fresh generation but writes no journal
  record. A cancel arriving while it is still preparing or starting is
  remembered (`Pending.cancelled`) and it is discarded as it lands
  (`reason: "cancelled"`). The launch whose request (without the message)
  equals the prepared one adopts it: same generation, no second
  preparation. Any other launch for that session retires it. A launch that
  adopted it retires it on every failure: a failed journal commit, and any
  engine answer short of acceptance (a 4xx is refused before the engine's
  claim, so the hub discards it by token and revokes). The engine is always
  told which pre-warm by its token, never by session alone. The idle
  backstop is `PREWARM_TTL` (5 min). `reconcile` keeps held pre-warms'
  credentials out of the sweep. `close()` discards them all. Refused as
  `unsupported` for lookout, remote, fork, worktree, template, workflow step,
  launch integration, and a record carrying `remoteOrigin`.
- **Engine** (`services/claudemon/src/providers/claude_stream/warm.rs`):
  `WarmSlot`, up to `MAX_WARM` (4) entries, one per session, keyed by
  token. `/sessions/prewarm` starts the CLI under an agent shim exactly as a
  cold resume would, with its shim record's transport `stream+prewarm`
  (`agent_shim::PREWARM_SUFFIX`) and the shim's `PREWARM_FILE` mark; a shim
  whose `shim.json` lacks `prewarm: true` (one that predates the mark) is
  killed and the pre-warm refused (`reason: "old-shim"`). It takes the
  worktree admission a launch in that directory takes
  (`reason: "worktree-busy"` while maintenance holds it), and releases it
  as soon as the pre-warm is listed in `GET /sessions/prewarm/held`
  (`[{session_id, cwd}]`), as a launch releases it once its row is
  registered. Worktree cleanup reads that list under its maintenance lease
  beside the session rows: artifact cleanup treats each `cwd` as a live
  session's (`load_worktree_cleanup_state`; a daemon without the route,
  404, has none), and dispatch cleanup (`remote_dispatch/readiness.rs`)
  refuses a worktree one runs in. So a held pre-warm never blocks
  `worktrees.create_reserved`, dispatch or artifact cleanup, and cleanup
  never reaps a directory a pre-warmed CLI runs in. The spawn carrying the
  hub's `warm` token claims it, and `spawn_session` adopts it if the
  `SpawnConfig` fingerprint matches and the process is still alive;
  adoption rewrites the shim record to the session's (`stream`) and removes
  the mark, so the adopted session survives engine and app-update restarts
  like any launch. If either step fails, the pre-warmed CLI is killed and
  the spawn boots cold. Otherwise too it boots cold. A
  message arriving while the CLI is still starting waits for it. A
  spawn-managed refused before its claim (any early 4xx) discards the
  pre-warm its token names (`WarmClaim`). `/sessions/prewarm/discard`
  takes `session_id` and `token`; a token that matches nothing held is
  remembered (last 16), so that pre-warm is refused (`cancelled`) if it
  arrives after its discard. Engine backstop: `WARM_TTL` (10 min).
- **Never wound down.** Every end the engine controls of an unclaimed
  pre-warm (discard, expiry, replacement, a dropped slot,
  `shutdown_children`, detaching or not) kills the CLI outright
  (`AgentProcess::kill`: SIGKILL to the group, or `Signal{9}` then `Stop` to
  its shim). A claimed one is its spawn's: discard and expiry no longer
  apply; adopted, it ends as any session does; not adopted (another
  configuration, its CLI gone, adoption failing, its spawn failing) it is
  killed outright too. When the engine dies instead: its shim sees the
  connection drop and, finding `PREWARM_FILE`, kills the agent at once; an
  engine that died before it ever connected is covered by the shim's
  pre-warm window (`--prewarm-secs`, default 60 s, capped by the orphan
  timeout); and the next engine's `reattach_shims`
  (`agent_shim::discover_killing_prewarms`) kills any `stream+prewarm`
  shim it finds instead of reattaching it. A CLI that could not be put under a shim is tied to the
  engine by the OS on Linux (`PR_SET_PDEATHSIG` SIGKILL) and Windows
  (kill-on-close job); on macOS it is not, so there the pre-warm is refused
  (`reason: "unshimmed"`). Residual: on macOS, the shim process itself
  crashing closes the CLI's stdin, and the CLI exits cleanly and appends
  its `cost-state` record.
- **SessionStart hooks:** a session with one configured (`--settings`, user,
  project, managed or plugin settings; `session_start_hook`) is not
  pre-warmed (`reason: "session-start-hook"`). It is never started with its
  hooks suppressed. Checked against the real CLI (2.1.353): a SessionStart
  hook runs as the `--resume` CLI starts, before any input.
- **Side effects a pre-warm that is discarded still has:**
  - a CLI process starts and exits;
  - a credential is minted and then revoked;
  - the session's MCP config file is rewritten, naming that later-revoked
    token;
  - skill bundles are materialized;
  - the cli_version probe runs.

  Checked against the real CLI (2.1.353): an idle `--resume` CLI writes
  nothing to the transcript. On a clean exit (stdin closed, or SIGTERM) it
  appends a `cost-state` record, even with no turn taken. A pre-warm is
  therefore always killed (see "Never wound down"), which writes nothing.
- **Measured savings** (this container, haiku, small session): a cold
  resume took 1.0-1.05 s from spawn to the first stream frame, about 0.3 s
  of it CLI boot to `initialize`. A pre-warmed one took 0.6-0.66 s from the
  message, with `initialize` answering in 6-7 ms. The saving is the boot,
  which grows with plugins, MCP servers and the machine. End to end
  (`native-harness live-prewarm`: native Controller, `workspacer serve`,
  real CLI), message to reply was 1066-1125 ms cold and 714-906 ms
  pre-warmed over three runs. The pre-warmed CLI's pid served the reply,
  and a discarded pre-warm left the row, unseen mark and transcript as
  they were. The probe reports `adopted` (the one `--resume` CLI running
  before the message is the one running after the reply) and compares the
  transcript file's bytes across a discard (`transcript_file_unchanged`).
- **Timing (`spawn-timing`):**
  - engine: `prewarm_spawned`, `prewarm_adopted` (`warm_age_ms`),
    `provider_initialized` (`prewarmed=`), and `first_reply` (message sent to
    the first `stream_event`/`assistant` frame, `prewarmed=`);
  - hub: `prewarm_ready`.

**New-thread pre-warm is not built.** A speculative start cannot be taken
back cleanly or matched to the launch that follows:

- `build_argv` (`services/claudemon/src/providers/claude_stream/driver.rs:316`)
  fixes the session id (`--session-id`, :359), model (:362), permission mode
  (:368) and MCP config (:376) in argv, and the cwd at spawn (:517). These
  are chosen in the New Agent form up to the moment of sending.
- The facade's `prepare` (`services/hub-rs/src/services/launch/session_facade.rs:154`)
  adds `--plugin-dir`, `--append-system-prompt` and profile settings per
  launch.
- A worktree launch creates its worktree before the CLI exists
  (`services/hub-rs/src/services/launch/agent_spawn.rs:969`).
- A new session's admission evidence (`dispatchAdmission`, :1027) and its
  proposed id (`admit_proposed_id`, :525) are journaled at launch; a discard
  would leave them behind.

## Verification

Run focused desktop and headless spawn/facade tests, generated-skill parity,
desktop-host integration, and the relevant provider/transport browser flow. Test
both an ordinary child and a manager because their instructions intentionally
differ.

## Daemon admission

Both managed and PTY daemon spawn paths participate in execution-engine
admission and persisted generation identity. Preflight happens before runtime
publication; an incompatible pinned engine does not silently fall back. See
[provider adapters](../modules/claudemon-providers.md#admission-versus-adapter-availability)
for the difference between raw adapter support and product launcher support.

## Entry-point limits

Desktop `initialPrompt` is a composer prefill, distinct from an explicitly sent
first `message`. Peer IPC spawn forwards a selected set of provider/model/cwd/
permission/message fields; it deliberately omits local profile and MCP-item
IDs and rejects local launch integrations. It checks `messageQueued` and sends
a separate message for an older peer that did not acknowledge it. Do not infer
that every local metadata field or launch feature automatically crosses this
branch. Dedicated worker dispatch has its own origin/admission contract.

Headless skill preparation is reached through successful facade building; a
deliberately disabled facade omits both the bearer and the skills.
`normalizeCwd` and the desktop twin trim ASCII whitespace, preserve non-ASCII
filename characters, and use home for empty input. Keep those semantics aligned
without treating normalization as a path authorization or existence check.

## Worktree lifetime and load evidence

Launch and artifact cleanup share a canonical per-gitdir admission fence.
Overlapping launches in one daemon reference-count the same exact owned fence;
maintenance remains exclusive. See
[cleanup and admission](../modules/worktree-artifact-cleanup.md). Automatic
cleanup runs in desktop/headless services, not only on renderer card closure.

`launch_total` and HTTP spawn acceptance do not measure provider readiness or
first output. The synthetic agent-load benchmark does not launch providers.
Session token minting synchronously rewrites its persistent token store, so
profile burst costs before changing durability or calling it a proven bottleneck.

## ACP agents

`launch.spawn` admits `provider: "acp"` and requires `acpAgent`, the id of an
entry under `acp.agents` in config (`services/hub-rs/src/services/launch/acp_agents.rs`,
`configured_agent`). The command, args and env come only from that entry;
unknown or empty ids and relative commands are refused, and `acpAgent` with any
other provider is refused. Profiles do not apply to ACP launches. The plan
records `settings.acpAgent` and `settings.acpAgentName`; a resume refills
`acpAgent` from the launch record (`agent_spawn.rs`). A peer cannot launch one
(`spawn_remote` refuses `acp`, and `Origin` says so before it asks the peer), and
the native app refuses to queue one. Jobs and `queue.submit` carry `acpAgent`;
such an item stays on the hub it was submitted to (`model::ACP_IS_LOCAL`).
`launch.models` takes `acpAgent`; `launch.providers` adds one row per agent
after the built-ins (`check_all` itself is unchanged, so remote readiness still
sees only built-ins). The native form (`apps/native/src/shell/acp_agents.rs`)
builds the whole list from a fresh `config.get`, because a save replaces it; it
never takes env values into its state. `acp` is a host-trusted config section:
`drop_host_trusted` removes it from a bus `config.save`. Its `env` values are
the owner's alone: `config::redact_host_secrets` (in the `config.get`,
`config.reload` and `config.save` handlers, keyed on
`Caller::keeps_host_trusted_config`) shows anyone else `<redacted>`, which MCP
`get_config` and catalog relays inherit because they read through
`config.get`. `merge_patch` puts the stored value back when the placeholder
returns for the same agent id. No other config section holds env values
(profiles name a token's variable only). The native app defaults ACP launches
to Ask (`Settings::default_access`).
Every built-in provider starts (`spawn_plan::can_start`). OpenCode and Pi run
everything unless told otherwise, so a launch that is to ask brings the asking
with it: see `modules/claudemon-providers.md`, "What OpenCode and Pi are given".

## Claude launch profiles (native)

The native Settings → Claude → Launch profiles pane edits hub profiles
(`profiles.list/add/update/remove`); `apps/native/src/shell/launch_profiles.rs`
owns parsing and `ui/shell/launch_profiles.rs` the pane. A profile is only
`configDir` plus `extraArgs`: typed options (model, agent, tools, dirs, Chrome,
safe mode, debug) are encoded as flags, and environment variables and settings
keys go into ONE inline `--settings '{"env":{...},...}'` object, because that is
the only per-launch env channel that works for a stream-transport `--print`
session (e.g. `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE`, which project settings
ignore). `LaunchOptions::parse` is lossless — unrecognised args round-trip in
`raw` — and `check()` refuses flags claudemon/the hub own (`owned_flag`: session,
transport, permission and output flags) plus a second `--settings`, since the
PTY wrapper merges hooks into the last one only. Fresh Claude launches from the
New session form send the `profileId` picked there (offered with two or more
profiles, starting on the default); resumes do not, the hub restores the
original profile itself. The searchable catalog
(`assets/claude/launch-catalog.json`, ~660 flags/settings/env vars) is research
from the CLI's own docs and binary; regenerate it when the CLI moves on.

### Which account a new session runs on

Decided once, in `SpawnCoordinator::choose_profile` (`launch/agent_spawn.rs`),
for every launcher (native, phone, `spawn_agent`, `respawn_with`, handoffs,
provider switches, jobs, the queue): the `profileId` the launch names (refused
if it no longer exists), else the profile recorded on the session it comes from
(`accountFrom`, `continuesFrom`, `parentSessionId`, `dispatchOwnerSessionId`, in
that order, the first whose profile serves the new provider), else the default
profile. The choice is recorded as `settings.profileId`. A resume or a fork is
left alone: its conversation lives in the account it ran on. An account the hub
chose never overrides the launch: its `--model`/`--effort` pins yield to the
launch's own, and its permission flags are dropped
(`spawn_plan::yield_to_launch`). Clients should not pick a default themselves.

`launch.models` for Claude lists one account's models: `profileId`, else the
account of `sessionId`, else the default. The engine is told the profile id only
and asks the hub for its folder (`set_profile_roots`), because
`/providers/claude/models` is an unauthenticated GET.

### Slow worktree setup

Each `projects.<path>.worktreeSetup` command is announced as it starts:
`launch.progress {sessionId, stage: "setup", command, index, total}` (only
callers that may `launch.spawn` receive it). On the first one native lets its
launch go to the background (`ControllerLoop::launch_progress`): `creating` and
`shown` are released with an early receipt, the session reads "Setting up the
worktree: …" (`LaunchState::setting_up`), and the hub's answer settles it later
through `LaunchState::late` without moving the selection. Launches with no setup
commands behave as before. An unnamed session's worktree and branch are named
from the first words of its task (`worktree_name`).

### Second accounts: shared assets and sign-in terminals

"New profile" in that pane asks for a name, its own config folder (empty:
`~/.claude-<name>`) and **Same as the default profile / Separate**. Same sends
`profiles.add { init: { shareAssets: true } }`: the hub
(`accounts/profiles.rs`, `share_claude_assets`) links `CLAUDE.md`,
`settings.json`, `skills`, `agents`, `commands`, `plugins` and `projects` from
the default profile's root (its `configDir`, else `CLAUDE_CONFIG_DIR`, else
`~/.claude`) into the new folder, creating missing ones in the default root
first (so a kept link never dangles). `.credentials.json` and `.claude.json`
are never linked: they are the account. A real file or a link elsewhere in the
way, or folders nested either way, refuse the whole add before anything is
made; nothing is moved. A failure part-way, or a failed save of the row,
undoes every link and copy made (`Shared::undo`). `shareAssets` is init-only
and not stored; the reply carries `shared: true` so a client can tell an older
hub that silently made a separate profile.

On Windows the directories become junctions (no privilege needed). The two
files can only be symlinks, which Windows allows an elevated process or with
Developer Mode on; otherwise (`ERROR_PRIVILEGE_NOT_HELD`) the file is COPIED
and the reply lists it in `copied`. Hard links are deliberately not used: the
CLI and editors save these files by replacing them, which splits a hard link
silently. Native carries `shared`/`copied` with the list it re-reads
(`Profiles.1`, `ShareOutcome`) and shows a warning.

"Sign in…" (and "Create and sign in") opens a terminal window keyed
`sign-in:<profileId>` (`sessions/terminal.rs`, `SIGN_IN_PREFIX`). Its
`terminals.create { profileId }` runs the profile's provider CLI in a PTY in
place of a shell — the configured `claude` binary, or `codex login` — with
the profile's config-root env, in the hub's home. The spawn is `plain`
(claudemon `SpawnPayload::plain`): a binary named `claude` otherwise gets
launch hooks on its argv and the task-tool env, as an agent would. `shell`
beside `profileId`, Copilot, and a relative `configDir` are refused. The reply
echoes `profileId`; a native client ends a shell from a hub that does not
(older hubs ignore the field and start a login shell).

Lifetime: the key names no session, so the window has no Dock button and is
never remembered across restarts. Closing it (or replacing it with another
pop-out) sends `Command::Close`, which SIGKILLs the process. A CLI whose
create answers after its request was replaced — window closed, or closed and
opened again — is killed on arrival (any terminal, not only sign-ins). The hub
also ends any sign-in terminal that has had no viewer for 45 s
(`SIGN_IN_GRACE`), which covers a client that crashed or quit before its kill
arrived. Asking "Sign in…" again while a finished sign-in's window is open
restarts it there.

### Installing and signing in from Provider setup

`terminals.create { setup: "install" | "sign-in", provider }` runs a command the
hub holds (`launch/models.rs` `install_command`, `terminals.rs`
`setup_command`): the client names only the step and the provider, and the
command shown on the card comes from the same function through
`launch.providers`' `install`. Native keys these `setup:<step>:<provider>`; they
live and die like sign-in terminals (`terminal::one_off`) and setup is read
again when one ends (`settle_setup_terminal`).

A process keeps the `PATH` it started with. `claudemon::search_path` holds what
was found since: `refresh()` asks the login shell again and only ever adds
folders, `current()` is what every provider lookup searches, and
`scrub_host_authority` hands it to the children, so a CLI found that way also
finds its `node`. The process environment itself is never changed (other
threads read it). `launch.providers { refresh: true }` and a start that finds
no CLI refresh. Resolve a provider binary against `search_path::current()`,
never `env::var("PATH")`. `WKS_NATIVE_KEEP_PATH` turns the refresh off.

