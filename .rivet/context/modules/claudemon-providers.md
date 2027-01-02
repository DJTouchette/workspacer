---
title: Claudemon Multi-Provider Adapters & PTY/Stream Transports
tags: [claudemon, rust, providers, transports, control-protocol, codex, opencode, subagent, copilot, rollout, thread]
related_paths:
  - "services/claudemon/src/providers/*.rs"
  - "services/claudemon/src/providers/adapter.rs"
  - "services/claudemon/src/session/state.rs"
  - "services/claudemon/src/session/store.rs"
  - "services/claudemon/src/session/store/channels.rs"
  - "services/claudemon/src/session/store/lifecycle.rs"
  - "services/claudemon/src/session/pricing.rs"
  - "services/claudemon/src/daemon/spawn.rs"
  - "services/claudemon/src/execution.rs"
owner: Damien Touchette
last_reviewed: 2026-10-14
---

# Claudemon provider adapters and transports

## Admission versus adapter availability

The hub starts every built-in provider and configured ACP agents
(`spawn_plan::can_start`). A compiled adapter or a historical captured session is
not proof that the current product launcher admits that provider.

`services/claudemon/src/execution.rs` defines the internal execution-engine
contract. Production installs the compiled claudemon implementation, with no
caller-selectable engine field on the spawn wire. Admission checks the selected
executable and persisted `EngineLease` identity before publication. Incompatible
or unavailable pins fail rather than falling back to another engine. Identity is
a compatibility lineage, not the binary build hash. Leases persist separately
from session rows that may not yet have a first hook event.

The native start/control paths keep their own delivery semantics. The engine
registry does not add universal request deduplication or prove that a cancelled
wait means the provider process has exited. Keep generation/ownership fences
when publishing state and cleaning up failed or superseded starts.

## Implementation map

| Adapter | Machine interface and session shape |
| --- | --- |
| `claude_stream.rs` + `claude_stream/` | Headless stream-json with bidirectional control messages |
| `codex.rs` + `codex/` | Local WebSocket app-server; headless thread or TUI/RPC hybrid |
| `codex_rollout.rs` | Finding a thread's rollout, the terminal's tailer, and the Workspacer-ID → native-thread sidecar |
| `opencode.rs` | Local HTTP server and server-wide SSE, with attached TUI |
| `copilot.rs` | One noninteractive JSONL process per turn, using a stable native session ID |
| `pi.rs` | Legacy TUI and stdio-RPC paths with different controls |
| `acp/` (`protocol.rs`, `driver.rs`, `sidecar.rs`) | Shared ACP client (newline-delimited JSON-RPC over stdio) behind a `Preset` trait |
| `antigravity.rs` | Thin ACP preset for the `agy acp` CLI |
| `acp_agent.rs` | Generic ACP preset for agents configured under `acp.agents` (`Provider::Acp`) |

These live under `services/claudemon/src/providers`. The two largest adapters
are folders whose parent file holds the module docs and re-exports:
`codex/{translate,requests,models,client,spawn,prompt,tui,rpc,turns}.rs` and
`claude_stream/{config,translate,control,driver}.rs`. The Claude context
inventory scanner is not adapter code; it lives in `session/inventory.rs`. Pure translators convert
provider messages to `AgentUpdate` values; the shared `apply_updates` layer folds
usage, conversation, plan and mode into the store. Drivers also own native
process/channel registration and lifecycle handling, so do not assume every
store write happens only inside the pure translator or shared apply function.

`daemon/spawn.rs` normalizes selection and chooses the native path through engine
admission. It stamps transport before relevant events can arrive. The serde
`Transport` default remains Pty for legacy snapshots; product-level default-to-
stream policy is in config/launch construction, not that enum default.

## Provider port (`providers/adapter.rs`)

Provider-specific decisions outside the drivers go through one trait,
`ProviderAdapter`, instead of `provider == "…"` string matches. Each driver
owns a stateless `static ADAPTER` next to its code: `claude_pty.rs` (Claude
PTY/hook path, plus the Claude-transcript helpers both Claude drivers share),
`claude_stream/adapter.rs`, `codex/adapter.rs`, `copilot.rs`,
`antigravity.rs`, `opencode.rs` and `pi.rs`. `UnknownAdapter` answers for a
provider id this build does not know (all capabilities off).

- **Lookup.** `adapter_for(&Provider, &Transport)` (or `session_adapter(state)`)
  for an existing session: Claude resolves by transport (stream →
  `ClaudeStreamAdapter`, otherwise `ClaudePtyAdapter`); the others ignore it.
  `managed_adapter(&Provider)` is the `/sessions/spawn-managed` and
  `/providers/:provider/models` admission: `None` means 400, and a managed
  Claude launch is always the stream driver.
- **Launch.** `spawn(ManagedLaunch)`, `prepare_spawn` (Codex's fresh-life
  context window), `claims_generation_at_spawn` (Codex publishes its row and
  claims the driver generation in one transaction), `honours_spawn_env` (the
  executable preflight searches the spawn env's `PATH`),
  `bills_claude_account` (config-root stamp), `lists_models`/`list_models`,
  `fork_plan` (Claude and Codex), and the PTY argv dialect
  (`pty_argv_model`, `set_pty_argv_model`, `set_pty_argv_context_window`,
  `tails_pty_rollout`).
- **Capabilities.** `interrupt_receipts` and `stamps_message_uuids` (Claude
  stream), `pty_model_command` (Claude PTY's `/model` fallback),
  `image_use`, `post_switch_context_confirmation`, `stops_when_idle`.
- **Conversation.** `chat_file`, `find_transcript`, `child_chat_files` and
  `children_of` (what the saved chats of a session and of its subagents lack of the
  provider's files: [saved chats](claudemon-chat-store.md)),
  `writes_claude_transcript`, `source_transcript`.

Controls that depend on a *registered channel* (permission mode, model
confirmation, Codex extras) still check the channel, not the adapter: a
channel exists only while its driver is live. The `adapter.rs` tests pin the
capability table against the name branches it replaced. Identity checks that
are really about Claude itself (account usage, Claude hooks and subagent
enrichment) use `Provider::is_claude()`.

`SessionState.provider` is the kernel `Provider`, and `Transport` is the
kernel enum re-exported; both serialize exactly as the strings they replaced.
Claudemon keeps its own `Copy` `SessionMode` and converts to the kernel's at
the boundary.

## Model catalogs and registered controls

Live model queries are cached by provider/binary key for ten minutes, with
coalescing for concurrent misses and stale-last-good fallback after a failed
refresh. A missing previous result remains an error. This cache key is not a
per-account authorization guarantee; a native CLI can still refuse a listed or
manually entered model at launch.

The actual registered store channels determine control availability:

- Claude stream has structured answer and permission-mode channels, plus model
  and interrupt controls.
- Codex, OpenCode, Copilot and Pi RPC use their supported model/interrupt paths;
  yes/no decision channels are not equivalent to Claude’s structured question
  protocol.
- What is typed into a Pi terminal while Pi starts stays in its editor, unsent, though
  the editor is up and bracketed paste is on. Pi 1.12 sets its title (`ESC ]0;`) once it
  takes messages, so the driver holds the first ones until then. Without a title for 60 s
  it types them all the same, and the chat says so.
- A Codex without an app-server is a plain TUI. A message typed there ends with an Enter,
  which at a question of Codex's is an answer: whether to trust the folder, how to sign in,
  which model to use (0.155 asks when one is gone), whether a command may run. So each
  message waits for its prompt, however long that takes (`codex/screen.rs`, which follows
  the screen): the cursor is in it, where a question hides the cursor. 0.155 and 0.180 show
  a prompt before they come to ask, with only `? for shortcuts` under it. Codex is up once
  it sets a title or says `ESC ]7501;state=idle` (0.180, also with titles off), or once more
  than that is under the prompt. The chat says what a message waits for, and a later engine
  gets it from the shim's record (`ServerRecord::waiting`). 0.180 goes to its list of tasks
  when the folder is not trusted: the message is given up, and the chat says so.
- The rollout of such a terminal is the one that a process in it has open to write to
  (`codex_rollout/held.rs`), also when it is an older one that its user went back to. Nothing
  in a rollout says which of two terminals in a folder it is of. 0.180 can hand the threads of
  all TUIs to one daemon, which then has the files open: the driver turns that off
  (`features.daemon_auto_start=false`; any `-c` does). A `/sessions/spawn` with
  `rollout_provider: "codex"` has to do that in its own `argv`, or its chat stays empty.
- Windows does not say who has a file open (`codex_rollout/scan.rs`). There it is the one
  rollout of the folder whose thread began after the terminal's process did, which no session
  has, and which no other terminal there can have written: one that was running when the
  thread began, and whose own rollout is not known. Two that start together stay without a
  chat rather than get each other's. An older thread is found only when the command says
  `resume`.
- Pi TUI retains input/decision plumbing but lacks the RPC path’s model and
  interrupt controls.
- The rollout reader registers no interactive control channels. Any terminal
  interaction belongs to the surrounding PTY path, not the tailer.

Missing channels fail closed or trigger an explicitly implemented fallback at
the caller. Match renderer `providerCaps.ts`, daemon registration and response
behavior; provider name alone is insufficient to infer a control capability.

## Claude stream

The adapter uses the native stream-json control protocol for permission requests,
questions, interrupt, permission-mode and model switching. Hooks can still supply
enrichment, but cannot take over a managed session’s mode/pending slot.

`background_tasks_changed` carries more than one kind of task. Agent work such
as local agents, teammates, and remote agents is distinguished from ambient
background work; a background shell must not keep an otherwise idle parent
Responding forever. The parent’s dispatch result does not end work while a
busy-holding agent task remains. Keep task classification, result handling and
background counts together.

Inventory enrichment is disk-backed after the init frame; translation remains
pure. See [Claude asset roots](claude-asset-roots.md) for path/origin resolution.

Code Mode (`CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1`) replaces most model-facing
tools with one `REPL` tool (alias `Eval`; input `{code, description?, timeout?}`)
whose script calls the old tools itself. The CLI does not persist those inner
calls to the session jsonl, so a PTY/disk transcript only ever shows the REPL row.
On the stream transport each inner call arrives as a `tool_progress` frame whose
`parent_tool_use_id` is the REPL use id, carrying `inner_call{tool_name,
tool_input, tool_use_id, phase}` (older builds: `repl_call{inner_tool_*}`); inner
ids start `repl_` or `toolu_cc_`. `translate.rs` flattens them into ordinary
ToolUse/ToolResult updates (`script_call`, `ScriptCalls`) under their own ids, so
every client gets file changes and diffs without knowing about Code Mode. Only
frames under a REPL parent seen on the main thread are taken — other
`tool_progress` frames with a parent stay dropped, and duplicate assistant/user
copies of script-call ids are skipped. The completion frame has no output, so the
result is empty: clients must treat an empty result as settled, not pending.

### Card ids, decisions and "Always allow" (managed providers)

**Card id.** Every card the Claude stream and Codex drivers park carries
`pending.raw.pending_id` (a string: the CLI control `request_id` / the codex
JSON-RPC id). The hub projects it as top-level `pendingRequestId`, and for an
approval also as `pendingApproval.requestId`. Clients echo it as `requestId` on
`sessions.approve` / `sessions.answer` (claudemon `/approve` and `/answer`
`requestId`).
- claudemon refuses a `requestId` that names a card other than the one shown,
  with 409 `{error, requestId, current}`.
- When an older client sends none, claudemon binds the decision or answer to the
  card shown when it arrived.
- The driver then drops it if its queue head has moved on. So an in-flight answer
  can never land on a newer card.

A hook's approval has no card id and is told apart by what it asks. OpenCode's and Pi's
have the id of the request.

**Decision channel.** The decision goes to the driver as ONE message,
`ManagedDecision {approve, always_option, note, request_id}`, on the decision
channel. There are no per-session side flags, so a second client's decision
cannot consume a flag that was meant for another card. `submit_managed_decision`
also accepts a bare `bool`: a plain yes/no.

**Legacy `decision:"always"` is exactly `"yes"`.** It is a plain allow on every
provider, with no `updatedPermissions`, `acceptForSession` or `persist`. Shipped
clients send it for their "Allow all" button on every approval, without having
shown anything that would be granted.

**Explicit always option.** The card lists what it offers:
- claudemon `pending.raw.always_options` (approval cards only):
  `Array<{id: string, label: string, scope: "session", kind: string}>`, `[]`
  when nothing is offered.
- The hub projects the same array as `pendingApproval.alwaysOptions`, present
  only when non-empty. The frozen `contracts/hub-snapshot-cases.json` rows
  still hold.
- `id` is `<pending_id>:<index>`, unique to that request.

The user grants exactly ONE option with `sessions.approve {sessionId,
decision:"yes", alwaysOption:<id>, requestId:<pending_id>}`.
- `alwaysOption` requires `decision:"yes"` AND `requestId`. The hub rejects it
  otherwise, and claudemon answers 400.
- claudemon answers 409 unless the shown card offers that `id`.
- The driver drops the decision if the option is not on its head card.

Claude stream suggestions come from `can_use_tool.permission_suggestions` (CLI
`PermissionUpdate[]`), allow-listed and rewritten to `destination:"session"`:
- Offered, one option each:
  - `addRules` with `behavior:"allow"`. `kind` is `addRules`; the label is
    `Always allow Bash(npm test:*) this session`.
  - `setMode` to `acceptEdits` only. The label is `Allow all edits this
    session`.
  - `addDirectories`. The label is `Always allow access to /x this session`.
- Dropped: `replaceRules` (it can wipe earlier session grants), removals,
  deny/ask rules, and any other mode (`auto`, `dontAsk`, `bypassPermissions`,
  `plan`).
- When the request has `suppress_always_allow_rule:true`, nothing is offered.

The answer is `{behavior:"allow", updatedInput, updatedPermissions:[<that one
update>], decisionClassification:"user_permanent"}`. The schema was read from
the CLI 2.1.299 bundle, and a stub test covers the end-to-end path. A live CLI
applying the rule is unverified.

The CLI's own permission mode is mirrored as claudemon `permission_mode`, which
the hub exposes as `observedPermissionMode`. It comes from `permissionMode` on
`system/init` and `system/status`, and from a confirmed `set_permission_mode`.
So an "Allow all edits" grant shows up in the session's state.

Codex offers at most one option, with id `<pending_id>:0`:

| request | `kind` | label | option → |
|---|---|---|---|
| command approval with `"acceptForSession"` in `availableDecisions` | `acceptForSession` | Always allow this command for this session | `{decision:"acceptForSession"}` |
| `item/fileChange/requestApproval` | `acceptForSession` | Always allow changes to these files / writes under `<grantRoot>` for this session | `{decision:"acceptForSession"}` |
| `item/permissions/requestApproval` | `permissionsSession` | Grant these permissions for this session | `{permissions, scope:"session"}` |
| MCP tool-call elicitation whose `_meta.persist` includes `"session"` | `mcpPersistSession` | Always allow this tool for this session | `{action:"accept", content:{}, _meta:{persist:"session"}}` |

`acceptWithExecpolicyAmendment` and `persist:"always"` are never sent: they
persist beyond the session. Codex's own default command decision list often
omits `acceptForSession`; when it does, no option is offered.

**Deny with a note.** Claude keeps `{behavior:"deny", message:"The user denied
this tool use and said: <note>"}`. Codex's `decline` carries no message, so the
driver does two things:
1. It answers `decline`.
2. It sends the note as a `Delivery::Steer` user message, `Denied <tool or
   summary>: <note>`, through the ordinary prompt path. The message is echoed
   in the conversation.

Any queued approval stays the card.

### Claude stream request queue

`can_use_tool` approvals, AskUserQuestion and MCP elicitations share ONE FIFO
(`ParkedCanUse`, `ParkedKind`), as the CLI's own UI queues its dialogs.
- Only the head is the card.
- `/approve` answers only an approval at the head; `/answer` answers only a
  question or elicitation at the head.
- Answering the head surfaces the next request of any kind, or releases the card
  to `Responding`.
- Nothing is cancelled or denied as "superseded".
- A turn-closing `result` drops the queue. A parked elicitation is answered
  `{action:"cancel"}` first, the CLI's own value for an abandoned dialog. The
  approvals and AskUserQuestion it drops get no reply, as before the queues
  merged.

### MCP elicitations on the question card (Claude stream + Codex)

`providers::elicitation` maps an MCP elicitation onto `Pending::Question`, the
one card every client already renders and answers through `/answer`. Claude and
Codex share the mapping. Elicitations park under YOLO too: they ask for the
user's data, not permission.

**Form mode** adds one question per top-level property:
- `enum` / `oneOf` const → options, labelled from `enumNames` / `title`. The
  answer sends the underlying value.
- `boolean` → `Yes` / `No`.
- `string`, `number` and `integer` → free text, parsed per type.
- `array` of enum → `multi_select`. The answer is comma-separated, and a
  comma-only answer counts as empty.

Each question's `header` is the property `title` (or its key). Its `question` is
the `description` (or title), plus ` (required)`. Questions follow Claude's
`property_order`; otherwise they follow the map order, which serde_json sorts.

A final consent question closes the card. Its header is `<server> asks`, its
text is the server's `message`, and its options are `Submit` / `Decline`. ONLY
an explicit Submit sends the user's data: option 1, or the label in any case.
Everything else declines, including unanswered, free text, an out-of-range
number, and a literal-text `"1"`.

The schema's limits are checked before anything is sent: `minimum`, `maximum`,
`minLength`, `maxLength`, `format` (email / uri / date / date-time),
`minItems` and `maxItems`.

**Url mode** is one question: the message, then ``The MCP server `<server>` asks
you to open:\n<url>``.
- The options are `Open` and `Decline`. `Open`'s `description` is the URL, so a
  UI can open it itself.
- Only `Open` (option 1, or the label) accepts, as `{action:"accept"}`.
- Only an absolute `http(s)` URL with a host is offered. Anything else is
  declined, with a notice.

**Replies.**
- An accepted form replies `{action:"accept", content:{key: typed value}}`. An
  empty optional field uses its `default` or is omitted.
- A decline replies `{action:"decline"}`.
- An answer the schema rejects is declined, and a notice explains why. Nothing
  is ever sent wrong.

**Who is asking.** Every question of an elicitation card carries
`PendingQuestion.elicitation = Some(<server>)`, set only by `form_card` /
`url_card`. The field is `skip_deserializing`, so an AskUserQuestion input (hook
`tool_input`, the MCP ask shim's arguments) can never set it. The hub projects
`pendingQuestionSource: "elicitation" | "question"` and `elicitationServer`
(only when every question is marked). Clients must treat a card as an MCP
elicitation, offer consent wording or open a link ONLY on that mark, never on
the card's shape: an agent can word its own question identically.

**Unsupported:** nested objects, arrays of objects, and other modes
(`openai/form`, `openai/userVerification`, …). Claude declines these, and so
does headless Codex; hybrid Codex leaves them for the TUI. Each case leaves a
notice.

**Claude wire**, from the CLI 2.1.299 bundle schemas `ba` / `aAo` (there was no
live MCP probe): the CLI sends `control_request {subtype:"elicitation",
mcp_server_name, message, mode?, url?, elicitation_id?, requested_schema?,
property_order?, title?, display_name?, description?}`. The driver answers
`control_response success {action, content?}`. Previously it answered with an
error reply, which the CLI turns into `cancel`. `pending.raw` is the CLI request
plus `pending_id`.

**Codex wire:** `mcpServer/elicitation/request` params are FLAT: `threadId`,
`turnId`, `serverName`, `mode`, `message`, `requestedSchema` | `url` +
`elicitationId`, and `_meta`. See 0.159 `v2/mcp.rs` `#[serde(flatten)]` and its
serialization test.
- Until 2026-10-13 the driver read `params.request._meta…`, so on the real wire
  MCP tool-call approvals never matched, and headless sessions declined them as
  unshowable.
- `elicitation_body` reads the flat params and still accepts a nested `request`.
- Forms park as `ParkedKind::Form` in the same FIFO as approvals and questions,
  and the reply adds `_meta:null`.
- `pending.raw` is the request params plus `pending_id`.

## Live provider status (receipts, MCP, hooks, fast mode)

`session/provider_status.rs` holds runtime facts a driver reports beside the
mode state machine. They are flattened into `SessionState`, so each is a
top-level snapshot key, omitted while it carries nothing. The hub's `compat`
projection copies them in camelCase.

| Claudemon key | Hub key | Shape |
| --- | --- | --- |
| `message_receipts` | `messageReceipts` | `[{uuid, state, at, mid_turn?}]`, newest last: at most 32, at most 10 settled (`completed`/`cancelled`), none older than 10 minutes but those still `queued`, which go when the session stops. `mid_turn` is true for a message written while a turn was running (the driver's own mode, just before the write): the CLI queues every message it reads, so only those are held. `state` uses the CLI's words: `queued`, `started`, `completed` and `cancelled`. |
| `mcp_servers` | `mcpServers` | `[{name, status, error?}]`. `status` is `connected`, `failed`, `needs-auth`, `pending` or `disabled`; Codex statuses are mapped onto that set. |
| `active_hooks` | `activeHooks` | `[{id, name, event, started_at}]` (`startedAt` on the hub). Hooks are removed when they respond, and cleared at turn end (a main-thread `result`, Codex `turn/completed`), on a driver respawn and when the session stops. |
| `fast_mode` / `fast_mode_disabled_reason` | `fastMode` / `fastModeDisabledReason` | The CLI's own `fast_mode_state` (`on`, `off` or `cooldown`) and its reason. It is never set from what we requested. |

`claude_status.rs` and `codex_status.rs` see each provider message before the
driver does. They consume only answers to their own requests, which use the
`wks-status-<n>` id namespace. One `StatusControl` channel per driver carries
`McpStatus`, `McpReconnect`, `FastMode` and `Interrupt`.
`SessionStore::submit_status_control` hands a request to that channel.

Claude stream wire facts, captured live on CLI 2.1.299 (2026-10-14):

- `{"type":"command_lifecycle","command_uuid":<our user-frame uuid>,"state":…}`
  arrives for every user frame we send. The sequence is `queued`, `started`,
  `completed`. An interrupted queued message reports `cancelled`. Only uuids we
  sent are recorded.
- The uuid is stamped by us. `POST /sessions/:id/message {uuid}` lets the caller
  choose it (it must be a UUID). The same value is the frame's uuid and, for a send
  into an idle session, the echoed `user_message.uuid` (rewind/fork id); a steer
  into a running turn is echoed without one, but its receipts still arrive
  under our uuid via `command_lifecycle`, and the
  echo names that uuid as `receipt_uuid`. That echo lands where it was sent,
  so its answer directly follows the reply it waited behind: the driver starts
  a reply that follows assistant text with a blank line, or the two would fold
  into one word. The reply's `message_uuid` names it for Claude
  stream rows only.
- A `--resume` of an id the CLI holds no conversation for draws one `result`
  (`is_error`, `errors: ["No conversation found…"]`, on newer CLIs also
  `startup_failure_reason: "resume_target_not_found"`) and an exit some 400 ms
  later. The row carries `resume_refused` from that frame until its next life:
  its log, with the message and the error, goes when it stops, and the CLI
  wrote no transcript, so nothing else tells a client its message was lost.
  The hub marks no unseen turn for it.
- With `--include-hook-events`, hooks emit `system/hook_started {hook_id,
  hook_name, hook_event}` and later `hook_response {…, exit_code, stdout,
  stderr, outcome: success|error|cancelled}`. The flag is added only when
  `claude --version` reports 2.1.204 or later. The version comes from the
  stream driver's single per-spawn probe (`cli_version`, the same one that
  gates `--thinking-display`), and both gated flags are spliced in right after
  `--replay-user-messages`, ahead of the caller's extra args. An
  `outcome: error` adds an `AssistantNotice`. No other hook becomes a
  conversation item.
- `mcp_status` returns `{mcpServers:[{name,status,config,scope,source,error?}]}`.
  Each turn's `system/init.mcp_servers` (`[{name,status,source}]`) also
  refreshes the list.
- `mcp_reconnect {serverName}` answers an unknown name with the error
  `Server not found: <name>`. A successful reconnect is followed by an
  `mcp_status` refresh.
- `apply_flag_settings {settings:{fastMode:true}}` returns plain success. On
  haiku the next init still said `fast_mode_state:"off"`; the reason changed
  from `sdk_opt_in_required` to none. Success means the CLI accepted the
  setting, not that fast mode is on. The state is read from `init`, `result`
  and the `initialize` answer.
- `interrupt` returns `{still_queued:[uuid…]}`. `cancelled` appears only with
  `cancel_queued`, which we never send. The receipt goes back to the caller of
  `POST /signal {SIGINT}` as `interrupt: {supported, still_queued, cancelled}`,
  filtered to our uuids, after waiting up to 5 seconds (otherwise
  `interrupt: null`). A notice is added only when our messages were left
  pending. Never resend `still_queued` messages: they run after the interrupt.
  Older CLIs report `supported:false`.

Codex wire facts. The MCP shapes were observed live on codex-cli 0.153.4; the
hook shapes come from the schema only:

- `mcpServer/startupStatus/updated {threadId,name,status:starting|ready|failed|cancelled,error,failureReason}`.
- `mcpServerStatus/list {threadId,detail,limit}` returns
  `{data:[{name,runtimeStatus,authStatus,…}]}`. `runtimeStatus` is null unless
  `threadId` is passed, and the reply waits for servers that are still
  starting.
- `config/mcpServer/reload` takes no params and returns `{}`. Codex has no
  per-server reconnect, so `sessions.mcpReconnect` reloads all servers.
- `hook/started` and `hook/completed {run:{id,eventName,status,sourcePath,entries}}`.
  Only `status:"failed"` adds a notice.
- Fast mode and interrupt receipts are refused on Codex.

The hub projection moves these fields to camelCase; it does not duplicate the
snake_case spelling. Changes apply to the row at once, but the row is published
at most once per 150 ms per session (`STATUS_PUBLISH_DEBOUNCE`). Fast mode and
MCP updates also rewrite the status line's older `capabilities.fast_mode`, MCP
count and `inventory.mcp_servers` status, so the two views agree. Only one MCP
status read per session is in flight at a time; concurrent callers share its
answer. The embedded engine runs `mcp-status` and `mcp-reconnect` in their own
two-slot pool, so they never hold the eight command slots that message sends
use. A message held before its driver registered keeps its reported uuid.

Daemon routes: `POST /sessions/:id/mcp-status` (waits at most 5 s), which returns
`{ok, mcp_servers}`; `POST /sessions/:id/mcp-reconnect {server}`, which only
accepts a server the row lists; and `POST /sessions/:id/fast-mode {enabled}`.
A session without a status driver gets 501, and a provider refusal gets 502.

Hub bus methods:

- `sessions.mcpStatus {sessionId}` returns `{ok, mcpServers}` (view and triage
  tiers).
- `sessions.mcpReconnect {sessionId, server}` returns `{ok, server}` (operator
  tier, because on Codex it reloads the whole MCP configuration).
- `sessions.setFastMode {sessionId, enabled}` returns `{ok, enabled}` (operator
  tier).
- `sessions.signal` now adds `interrupt: {supported, stillQueued, cancelled}`
  (or `null`), plus `interruptError` when the CLI refused the interrupt.
- A delivered `sessions.sendMessage` result carries `messageUuid` when the driver
  stamped one.

Hub message queue: every delivery attempt mints `Entry.message_uuid` and
stamps it on the frame. A rejected attempt is retried under a fresh uuid. An
uncertain report records `messageUuid`. When a row's `message_receipts` shows
exactly that uuid as `started` or `completed`, `Queues::confirm` turns
`queueUncertain` into `queueConfirmed {id, text, messageUuid, delivery, at}`.
Confirmation never resends and never lifts a pause. A receipt that arrives
before the acknowledgement times out makes the attempt count as sent.

PTY Claude spawns (`argv[0]` stem `claude` with no `rollout_provider`) get
`CLAUDE_CODE_ENABLE_TODO_TOOLS=1` unless the caller or the daemon environment
already set it, as the stream driver does.

## Native child cards and Claude artifact replay

The native client joins provider child IDs to dispatch tool IDs separately from
Workspacer `spawn_agent` session receipts. Both use compact child cards, with
different source icons. Reported cumulative usage and runtime model metadata stay
separate from requested model/context selection. Missing measurements and the
Claude artifact reader's unknown-start sentinel remain unknown.

`session/claude_subagents.rs` discovers only the exact Claude session transcript
under spawn-authorized roots and reads known children within that parent's
`subagents` directory. This supplies standalone native metadata without relying
on Electron's hook setup. Hooks enrich child rows without claiming the managed
parent's mode, pending decisions or background-task counts. Async artifact scans
are fenced against newer hooks and changed session generations. A start once told
stays: the native app takes an earlier `startedAt` for an older run. Parent Input is
not completion evidence for a detached child.

The parent-scoped `sessions.subagentConversation` route now serves Claude and
Codex. A Claude child's conversation is a saved chat of its own, brought up to its
file first when it can still be read. With `sinceSeq` (the engine's `?since=`) the reply is
only the items after it and echoes `since`; without the echo (an older hub or
engine, or a transcript that no longer continues from there) it is whole. The
native app polls a running child that way, and reads it whole on entering it, on
a new connection and on Refresh. Child replays number items one by one, which is
what makes that a plain slice: a reply that folds items must not echo `since`.
Native previews are bounded, read-only snapshots with
explicit refresh; they do not create independent Workspacer sessions for native
provider children.

## Codex ownership, controls, and resume

Hybrid mode lets the native TUI own the thread; the RPC client discovers and
resumes that thread to subscribe. Headless mode starts or resumes it through RPC.
Keep these bootstrap paths separate: a just-created thread and an acknowledged,
subscribed thread are different states. Pending prompts/settings must wait for
the appropriate bootstrap acknowledgement; a later RPC response reusing an ID
must not be mistaken for the one-time thread-start reply.

The adapter switches model/settings with `thread/settings/update` and interrupts
with the structural turn control. Requested context-window configuration is
passed at spawn; it is not a live context-capacity switch. A resumed native
thread is found through `codex_rollout::thread_for`, and its chat is brought up to
its rollout ([saved chats](claudemon-chat-store.md)). In daemon spawn logic a known resume thread forces stream
mode; a requested resume with no recorded thread warns and starts fresh.

The desktop’s explicit Windows PTY choice uses `spawnCodexHybrid`; Windows stream
mode goes through the app-server path. The desktop hybrid now checks facade
readiness and injects an operator identity token/MCP configuration. It is no
longer a “manager with no tools” exception. The daemon’s own failed app-server
fallback is another path, with its own TUI argv and generation-owned cleanup.
Do not conflate either fallback with the read-only rollout parser.

Turn failure is principally reported on `turn/completed` with failed status/error;
terminal out-of-band errors also surface, while retryable notifications are not
immediately treated as final failure. Preserve the error before the Idle update.

### Codex server requests, steering, and async questions

`*/requestApproval`, `item/tool/requestUserInput` and MCP tool-call approval
elicitations park in ONE FIFO (`ServerRequests`). Only the head is shown as the card. An
`/approve` answers only an approval at the head, and an `/answer` only a question at the head.
A request from an older turn of the same thread is stale and is pruned. Reply shapes:

- A question parks as the same `Pending::Question` Claude's AskUserQuestion uses
  (plus `secret` for `isSecret`). The reply is
  `{answers:{<questionId>:{answers:[label]}}}`. Free text is encoded the way Codex's
  own picker does it (`"user_note: …"`, behind `"None of the above"` when `isOther`).
  `isBlocking:false` is answered `{answers:{}}` after 120s, as Codex's TUI does.
- `item/permissions/requestApproval` gets the granted profile
  `{permissions, scope:"turn"}`, never `{decision}`.
- In codex 0.159, `tool_call_mcp_elicitation` is on by default. Every approval of an MCP
  tool without `readOnlyHint` (our facade and AskUserQuestion tools included)
  arrives as `mcpServer/elicitation/request` with (flat)
  `_meta.codex_approval_kind:"mcp_tool_call"`. Allow is
  `{action:"accept", content:{}}`; deny is `decline`. Declining these blindly breaks
  every MCP tool call.
- Form/url elicitations park as question cards (see "MCP elicitations on the
  question card" above). Unsupported ones and unknown methods: headless declines
  them or answers `-32601`. Hybrid leaves them unanswered. Codex sends a thread's
  requests to every connection and takes the first reply, so a refusal would
  pre-empt the TUI.
- `serverRequest/resolved` drops a parked request, and so does `turn/completed` /
  `turn/failed` for its turn or thread. Releasing the card writes `Input` when no
  turn runs, never `Responding`.

The driver and the MCP AskUserQuestion shim register separate answer channels
(`register_managed_answer` / `register_ask_answer`). `/answer` routes strictly by
the card's `PendingOwner`. A known owner without a channel is refused, not
handed to the other feed. One shared slot let the shim's unregister strip the
driver's channel for the rest of the session.

The driver uses one prompt channel (`register_managed_prompt`, `ManagedPrompt
{text, delivery}`), so send order is kept:

- A send while a turn runs is `turn/steer` with `expectedTurnId`. Only one steer is
  ever unacknowledged, and later sends wait behind it.
- A refused steer goes back to the front of the queue. "No active turn" clears the
  tracked turn and starts a new one. A mismatch steers into the turn that was found.
  A not-steerable turn waits for that turn to end.
- `TurnTracker` ignores other threads' notifications.
- A message held on a turn that has been silent for 60s goes out as `turn/start`. In 0.159
  `turn/start` is start-or-steer, so this is safe while a turn runs.
- `Delivery::Now` sends `turn/interrupt` and starts the message as the next turn.
- Errors to our own requests are tracked by id (`TurnInput::inflight`) and surfaced.

`request_user_input_async` / `send_message_to_user_async` arrive as an
`agentMessage` item with `delivery:"async"`. They come only on `item/started` +
`item/completed`, with no deltas. Questions become `ConversationItem::AssistantQuestions`
(wire kind `assistant_text` plus `questions`, `async:true` and `item_id`). It is non-blocking
and never parks. Driver notices are `AssistantNotice` (`assistant_text` +
`notice:true`). Any client that coalesces streamed assistant text MUST NOT merge
an item carrying `questions`/`async`/`notice`, and must not append later deltas to it.
A reader that asks what the agent said last skips items with `notice:true`: they are
Workspacer's words, not the agent's.
The desktop applier marks such a turn `sealed`. Codex's desktop answers async questions
as ordinary input in this envelope:
`<send_user_message_question_reply>[{"questionItemId","question","answer"}]</send_user_message_question_reply>`
(see codex `tui/src/async_question_reply.rs`).

Plans use `turn/plan/updated`, including camelCase `inProgress`; partial plan delta
text is not an authoritative complete plan. Subagent identity joins three shapes:

- `thread/started` uses the child thread ID only when parent metadata is present.
- `subAgentActivity` uses `agentThreadId`, not the activity item ID.
- `collabAgentToolCall` uses `agentsStates` keys, falling back to receiver IDs;
  the sender is not the child. This path can also emit the tool card.

A requested model on a spawn-tool argument is not proof of a child’s configured
model. Preserve the distinction tested by the adapter. Child conversation replay
uses known parent/child membership before reading the rollout by thread ID.

### Codex access levels

`workspacer_kernel::CodexAccess` names the four, least first. Codex gets each as
a sandbox plus an approval policy (`codex/rpc.rs` `posture`):

| wire | sandbox | approvals | what it can do |
|---|---|---|---|
| `read-only` | `read-only` | `on-request`, the user reviews | reads and runs what changes nothing; asks for more |
| `workspace` | `workspace-write` | `never` | writes in its folder and the temp folder; the rest is refused |
| `ask` | Codex's own config | Codex's own config | as before levels existed |
| `yolo` | `danger-full-access` | `never` | anything |

- An unknown word reads as `read-only` (`CodexAccess::read`); Claude's words and
  an empty one read as `ask`. `launch.spawn` keeps saying `skipPermissions` for
  the old two; only the sandboxed two travel as `permissionMode`, and naming one
  beats every full-access setting (hub `launch/codex_access.rs`).
- `/permission-mode` takes all four on a chat session. The new level goes out
  with the next `turn/start` (`sandboxPolicy`, `approvalPolicy`,
  `approvalsReviewer`), which Codex keeps for later turns; a turn already
  running keeps the old one. A terminal session refuses: its TUI owns access.
- A resume or fork is held to the level the thread was last at. The engine keeps
  it in `~/.workspacer/codex-threads/<id>.json`, the hub in the launch record, so
  a client that cannot read the level does not widen it.
- A linked hub must list the level in `fleet.dispatchCapabilities.codexAccess`;
  `federation.rs` `forward` asks before a launch, queue item or job goes there.
  `launch.providers` carries the same list for clients.
- Codex gives a thread it resumes or forks its last sandbox again, and starts
  some turns itself (reviews, a goal's next step) at whatever the thread was last
  told. So `ask` is stated on a thread that was ever at another level, and while
  the thread still has more than the session's level (`thread_has_more`) an
  active goal is paused and a review or goal is refused until the next message.
- A new `workspace` thread starts read only and its first turn opens the folder.
  Codex writes a folder down as trusted, in the user's `config.toml`, when a
  thread starts there able to write; that gives every later session in it more.
  Its `config` leaves out the user's own `writable_roots`; a thread created at
  another level keeps them after a live switch, which the chat then says.
- `workspace` keeps `.git` read-only, so `git commit` is refused, and it refuses
  MCP tools that are not marked read-only (`send_message`, `spawn_agent`).
- What it refuses at the sandboxed two reaches the chat as a `blocked` Decision
  (`codex/refusals.rs`). An unapproved MCP tool is read off its item. "Command
  denied by sandbox" is only Codex's guess (a test run printing "sandbox" gets
  it), so the command's real output in the thread's rollout decides. A refused
  edit or escalation sends no event and is in the rollout alone. Most models run
  tools from a script (`exec`), where one call holds several and a refusal is a
  line of its output: test with one (`gpt-5.5` calls tools directly). A command
  kept from the network looks like any failure, and a subagent's own refused
  edits are not read.

### Codex extras (background terminals, plan mode, review, goals, names, Windows sandbox)

`providers/codex_extras.rs` rides the ws driver loop beside the chat path. Its
requests use string ids `wks-extras-<n>`; `Extras::intercept` consumes their
responses before `handle_message`, `Extras::observe` reads every message after
it. Every method is optional. Real Codex answers a method it does not know
with `-32600 "Invalid request: unknown variant `X`, expected one of …"` (its
whole method list); `-32601` / "method not found" is treated the same, and
"requires experimentalApi capability" names the opt-in. Such an error marks the
feature unavailable, or is returned to the HTTP caller as text ("this Codex
build does not support <method>", "<method> needs the codex.experimentalApi
opt-in"); any other Codex error is relayed clipped to 300 bytes. Codex 0.153.4
already has every method used here (checked with `generate-json-schema
--experimental`). Nothing waits on a reply inside the loop, so a missing method
can never wedge a session. Bootstrap results (id 2 resume, id 101 start) are
read only when they carry a `thread`, and id 101 only once.

**Experimental opt-in.** Config `codex.experimentalApi: true` → spawn payload
`codex_experimental_api: true` → `initialize.params.capabilities =
{experimentalApi: true}`. Only these need it: `thread/backgroundTerminals/*`,
`collaborationMode/list`, and `turn/start.collaborationMode`. Default off.

**Background terminals.** A `commandExecution` item with `processId` and
`source: "unifiedExecStartup"` (or no source) is tracked. It becomes a
`background_task_list` row (`id: "codex-<processId>"`,
`taskType: "local_bash"`, `description` = command, `toolUseId` = item id) when
it is still running at `turn/completed`, when `terminalInteraction` (or a
`unifiedExecInteraction` item) targets it, or when
`thread/backgroundTerminals/list` (opt-in, sent after each turn) lists it.
`item/commandExecution/outputDelta` feeds a daemon-owned log under the user's
local data dir — `<data_local>/workspacer/codex-terminals/<session>/<task>.output`
(`~/.local/share/…` on Linux, `%LOCALAPPDATA%\…` on Windows), see
`providers/codex_terminal_logs.rs` — so `sessions.taskOutput` reads it. Unix:
dirs `0700` and must be the user's own real directory, files `0600`,
`create_new` + `O_NOFOLLOW`. Bounds: 256 KiB buffered before promotion, 8 MiB per
log, 32 MiB per session. An evicted row loses its log, the driver's end removes
the session dir, and daemon start sweeps dirs untouched for 7 days. The
terminal's `item/completed` closes the row (`completed`/`failed`,
`summary: "exit code N"`). `sessions.taskStop` sends
`thread/backgroundTerminals/terminate {threadId, processId}` (opt-in; otherwise
502 naming the opt-in) and marks the row `stopped`. For managed providers,
`background_tasks` = running subagents + running task rows. Background terminals
never move the session mode.

**Plan mode.** When `collaborationMode/list` offers a `mode: "plan"` preset,
the snapshot carries `collaboration_mode: "default"` and `/permission-mode`
accepts `plan` for a Codex ws session (409 `PlanUnavailable` without the
preset; other managed sessions keep the 400 ask/yolo vocabulary). Plan rides
BESIDE the approval posture: a `plan` switch keeps the ask/yolo flag and
answers `{ok, mode: "ask"|"yolo", collaborationMode: "plan"}`, so the hub's
`livePermissionMode` stays the posture and a UI shows both (posture from
`livePermissionMode`, plan from `collaborationMode`). `ask`/`yolo` leave plan.
Codex persists the mode with the thread: a resume result's `collaborationMode`
and every `thread/settings/updated.threadSettings.collaborationMode` (ours or a
TUI change) re-seed the state, so a thread restored in plan stays in plan and
leaving it sends `mode: "default"` explicitly. Without the opt-in a thread the
TUI put in plan still shows `collaboration_mode: "plan"`. Every GUI `turn/start` then carries `collaborationMode: {mode:
"plan", settings: {model, reasoning_effort: <preset's>, developer_instructions:
null}}`. After `ask`/`yolo`, turns carry `mode: "default"` with the thread's
effort. The model comes from the spawn, the thread/start/resume result, or
`thread/settings/updated`. With no known model, the field is skipped. A
completed `plan` item becomes assistant text: `"\n\n**Proposed plan**\n\n<text>"`.
`item/plan/delta` is not rendered.

**Review.** `POST /sessions/:id/review {target, delivery?: "inline"}` →
`review/start {threadId, target}`. Inline only: detached is deprecated in 0.159
and its findings land on another thread. `target` is rebuilt from typed
fields: `uncommittedChanges`, `baseBranch{branch}` (not starting with `-`), `commit{sha(hex), title?}`,
or `custom{instructions}`. `enteredReviewMode` (started) → notice
`"Codex review started: <review>"`. `exitedReviewMode` (completed) → notice
`"Codex review finished"` + assistant text = Codex's rendered review.

**Goals.** After subscribing, the driver sends `thread/goal/get`.
`thread/goal/updated|cleared` (own thread only) keep snapshot
`goal: {objective, status, tokenBudget?, tokensUsed?, timeUsedSeconds?}` in step.
`POST /sessions/:id/goal {objective?, status?, tokenBudget?}`: `tokenBudget`
null clears it, absent leaves it alone. `POST /sessions/:id/goal/clear`.

**Thread name.** Snapshot `thread_name` comes from the resume/start result's
`thread.name` and from `thread/name/updated`. `POST /sessions/:id/thread-name
{name}` → `thread/name/set`. The hub ranks label sources: launch label
(`sessions.rename`) > cwd rename > `thread_name` > hub auto-title. A hub auto-title
also names a Codex thread that has no name yet, and no title model call is
made for a Codex thread that already has a name.

**Windows sandbox** (Windows hosts only; `cfg!(windows)`). `windowsSandbox/readiness`
is sent right after `initialize` → snapshot `windows_sandbox: {ready, status,
detail?}`. A not-ready status and `windows/worldWritableWarning` (which sets
`detail`) each post a notice at most once per session, and only when the
session is not bypassed (yolo runs outside Codex's sandbox). `POST /sessions/:id/windows-sandbox/setup
{mode?: elevated|unelevated}` (default elevated) →
`windowsSandbox/setupStart {mode, cwd}` and sets `status: "settingUp"`.
`windowsSandbox/setupCompleted` re-queries readiness, or sets
`status: "setupFailed"` with the error. On other hosts the request is refused
without contacting Codex.

HTTP replies are `{ok: true, result: <Codex result>}`. Other replies: 400 bad
params, 404 no session, 501 no live Codex ws driver, 502 Codex refused (`error`
text), 504 no answer within 20 s.

Hub bus (owner tier only — none are in the view/triage scopes): `sessions.review
{sessionId, target, delivery?: "inline"}`, `sessions.setGoal {sessionId, objective?,
status?, tokenBudget?}`, `sessions.clearGoal {sessionId}`,
`sessions.windowsSandboxSetup {sessionId, mode?}`. Each answers `{ok:true,
result}` or fails with the daemon's own error text. `sessions.rename {sessionId,
name}` sets the launch label (any provider with a launch record) and, for a live
Codex session, the thread name. It answers `{ok, label, codexThreadNamed?,
codexThreadError?}`. Snapshot camelCase aliases: `threadName`, `windowsSandbox`,
`collaborationMode`; `goal` is published as-is.

## OpenCode and Copilot

OpenCode’s `/event` feed is server-wide. Driver filtering must use the correct
session-ID field for each event shape so child sessions do not become the
parent’s text. A child's permission request is the exception: it is shown, and answered
in the child's session, or the child waits forever. The adapter observes plans through todo tools, supports per-message
model selection, and interrupts through the native session abort endpoint.

Copilot starts one process per turn with the stable session ID, retaining the
session between turns. Model/effort changes apply to the next process invocation.
Its current model-list implementation exposes `auto` after a CLI liveness probe;
free-text model input can still be refused by the account/native CLI. Historical
CLI probes explain that implementation, but are not a current vendor-wide model
catalog or guarantee about future versions.

Copilot’s terminal result is top-level and its usage is cumulative; individual
model-call usage has a different scope. `turn_outcome` considers the result,
exit status, stderr and output instead of treating process exit alone as success.
Subagent lifecycle frames carry child identity, while the child’s own prompt,
tools and reply must not be folded into the parent conversation. Todo notifications
trigger reading the provider’s local todo store rather than inventing a plan
from an empty notification payload.

Native permission labels/flags are provider-specific. Copilot’s noninteractive
path is not Claude’s interactive approval picker, and legacy ask/yolo spelling
is not a Workspacer tool grant. Treat captured CLI behavior as version-specific.

### What OpenCode and Pi are given

Both run every tool unless told otherwise, and neither takes Workspacer's MCP
server as a flag. So a launch brings both with it, and writes nothing into the
project or the CLI's own config: the facade's URL holds a credential.

- **OpenCode** (`providers/opencode/config.rs`): `OPENCODE_CONFIG_CONTENT`, merged
  into the user's own value if they set one. OpenCode merges it over its config
  files key by key, a key that is there already keeps its place, and the last
  permission rule that fits counts. Hence ours have a name that no config uses (`bash *`, `git_**`), and the
  user's own rules are said again after them. A session that is to ask reads the
  config twice first (`opencode debug config`, with and without the project's): a
  repository does not decide that nobody is asked. `plan` and `explore` get their
  denial of edits back, since a rule for all agents comes after an agent's built-in
  ones. JSON objects are kept in the order they were written: `serde_json::Map` sorts.
- `opencode debug config` cuts its answer off at a full pipe: read it from a file.
  It also says `***` for a rule whose name sounds like a secret's; `debug agent` does not.
- OpenCode puts `{env:…}` and `{file:…}` into the variable's text, so a `{` in a name
  that a project chose is written as an escape.
- The rules only keep a repository's *config* from loosening what is asked. Its
  `.opencode` plugins and its local MCP servers run as OpenCode starts, whatever they say.
- A stop withdraws an open request in both, and neither says so: the queue of cards
  is cleared as the turn ends.
- OpenCode's own `question` tool is denied: only its terminal shows the question, and
  the chat would wait for ever. `workspacer_ask` is there instead.
- **Pi** (`EXTENSION_TEMPLATE` in `providers/pi.rs`): one `-e` extension, mode 0600.
  `pi.registerMcpServer` is there since Pi 0.99; an older one runs without the tools
  and the chat says so. Tools are registered as `direct`, or the model would see
  them only after a search. A `tool_call` handler asks through `ctx.ui.confirm`,
  which arrives as an `extension_ui_request`.
- Neither can go from Full access to Ask while it runs: the asking is part of the
  launch (`register_managed_yolo`, `spawned_yolo`).

## Shared data and errors

`UsageAcc` distinguishes cumulative and additive provider reporting. Codex and
Copilot opt into token-based dollar estimation when native dollar figures are
absent; user overrides participate in the shared pricing lookup. Copilot’s account
charge and a session’s estimate remain separate. See
[usage accounting](../domains/usage-accounting.md).

Rate-limit updates merge fields rather than replacing a whole reading when one
event reports only reset time. Monthly overage is a distinct bucket, not five-hour
usage. Context-health samples have stricter runtime provenance than display
percentages; generation/model boundaries invalidate stale samples.

`AgentUpdate::Error` (the turn failed) and `SideError` (something beside it did)
become assistant text with the shared error marker, a trailing newline and an
`error` field: `ConversationItem::agent_error` is the only place that words one.
Text with `error` never coalesces, but apps and engines from before the field
still join it with what follows, so the newline stays. Chats saved earlier have
only the marker: a reader of errors needs both. Keep
`contracts/agent-error-marker-cases.json` and the fleet parser in agreement.

## Validation

From `services/claudemon`:

```bash
cargo test --lib execution::tests
cargo test --lib providers::
```

The suites cover translators, native-argv construction, fake app-server drivers,
boot acknowledgement and generation cleanup. Some real-CLI/platform fixtures are
explicitly ignored. A passing mock driver does not certify the installed external
CLI, real account permissions, or every Windows/macOS transport. For source changes,
also run the calling launcher and relevant model/context/error contract tests.

## Conversation history: compaction, reasoning, rewind, revert and fork

New conversation-item kinds and fields. Every client keys on `kind` and skips
kinds it does not know (native `Item::display`, TUI, desktop applier, m-next),
so older clients ignore them safely.

| Shape | Meaning |
| --- | --- |
| `{kind:"reasoning", item_id, text, timestamp?}` | The model's shown reasoning. Streams as FRAGMENTS: same-`item_id` items append, like `assistant_text`; the retained log folds a trailing same-id fragment. Never merged into `assistant_text`. |
| `{kind:"compaction", trigger?, pre_tokens?, post_tokens?, timestamp?}` | Everything before it was summarized out of context. `trigger` is `"manual"`/`"auto"` (Claude only). |
| `user_message.uuid?` | The provider-facing id of that user message: the uuid the Claude stream driver stamps on the frame (= the CLI's message uuid, echoed back by `--replay-user-messages`), the transcript row's `uuid` on replay, or the echo id the Codex driver matches to codex's `userMessage` item. Absent when unknown, and on a Claude message sent while a turn runs (a steer): the CLI files it under a uuid of its own (observed live on 2.1.299), so no rewind or fork can name it — offer rewind/fork only on items that carry a `uuid`. The transcript (2.1.358) has no `user` row for a steer, only an `attachment` row of type `queued_command`: `prompt` (text or blocks), `source_uuid` (the uuid it was sent with, so `receipt_uuid` here) and `commandMode` (`prompt`; `task-notification` for the CLI's own). `RowReader` drops it when a `user` row repeats it. |

Session row: `compacting` (bool), `compaction_count`, `last_compact_at` are now
also driven by managed drivers (`SessionStore::set_compacting` /
`note_compaction`), not just the PreCompact/PostCompact hooks.

Sources:

- Claude stream: `system/status {status:"compacting"}` sets `compacting`;
  `status:null` (live: `{status:null, compact_result:"success"}`) clears it;
  `system/compact_boundary {compact_metadata:{trigger, pre_tokens,
  post_tokens}}` is the boundary. `thinking_delta` streams into
  `reasoning` (`item_id` = `<api message id>:<block index>`); a thinking
  block in the `assistant` frame lands whole only when its message did not
  stream. Current models default to an omitted thinking display
  (`thinking_display:"updates"`: empty `thinking`, only `estimated_tokens`),
  which produces nothing. So stream spawns add `--thinking-display
  summarized` (a hidden CLI option) when `<bin> --version` (cached per
  resolved binary) is ≥ 2.1.221 and nobody chose a display: no
  `--thinking-display` / `--thinking disabled` in the extra args and no
  `showThinkingSummaries` key in the config root's or project's settings.
  Verified live on 2.1.299: summarized `thinking_delta` text streams.
  Transcript rows: `system/compact_boundary {compactMetadata}` and non-empty
  thinking blocks map to the same kinds (PTY sessions and resumed history).
- Codex: `item/reasoning/summaryTextDelta` streams by `itemId`;
  `summaryPartAdded` with `summaryIndex>0` adds a paragraph break; raw
  `item/reasoning/textDelta` is NOT streamed. The completed `reasoning` item
  (summary joined, raw `content` only when no summary) is dropped when its id
  already streamed. `contextCompaction` item started/completed brackets the
  compaction; the deprecated `thread/compacted` only adds a boundary when the
  turn has none.
- Handoff briefs and summary sources skip `reasoning` and `compaction`; the hub
  MCP last-message reduction skips them inside a reply run.

Controls (one store channel, `register_managed_session_control` /
`ManagedSessionControl {action, reply}`; drivers answer with the provider's own
result or error text). Naming is deliberate: **rewindFiles restores FILES
(Claude), revert drops TURNS (Codex)**; each provider refuses the other with an
error naming the alternative.

| Bus method | claudemon route | Claude stream | Codex |
| --- | --- | --- | --- |
| `sessions.compact {sessionId, instructions?}` | `POST /sessions/:id/compact {instructions?}` | `/compact [instructions]` as a user message (documented headless path; verified live on 2.1.299) plus a `slash_command` echo; reply `{queued:true}` | `thread/compact/start {threadId}`; reply `{}` |
| `sessions.rewindFiles {sessionId, userMessageId, preview?}` (`preview` is the dry run) | `POST /sessions/:id/rewind-files {user_message_id, dry_run?}` | `rewind_files` control request; reply `RewindFilesResult {canRewind, error?, filesChanged?, insertions?, deletions?, skippedLinks?}` | refused |
| `sessions.revert {sessionId, userMessageId \| beforeTurnId}` | `POST /sessions/:id/revert {user_message_id?, before_turn_id?}` | refused | `thread/revert {threadId, beforeTurnId}`; on success the shown conversation is cut before that turn's user message (a `reset` delta) |

HTTP answers: `200 {ok:true, result}`, `502 {ok:false, error}` (provider
refused), `501` (no live stream/Codex driver), `504` (no answer in 30s), `400`
for ids that are not bounded plain ids. All three bus methods are full-tier only.

Claude stream sessions always run with `--replay-user-messages` (replayed text
frames carry `isReplay:true` and render nothing: the `user` arm reads only tool
results) and `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true` unless the spawn
env or daemon env chose a value. Verified live on 2.1.299 (persisted session,
haiku): after a Write, `rewind_files {user_message_id:<our stamped uuid>,
dry_run:true}` answered `{canRewind:true, filesChanged:[<abs path>],
insertions:0, deletions:1}` and the real call `{canRewind:true,
skippedLinks:0}` and removed the file; the transcript's user row carried the
same uuid. A session started with `--no-session-persistence` has no
checkpoints: every rewind there answers "No file checkpoint found for this
message." (a dry run as a success with `canRewind:false`, a real one as a
control error).

Fork (claudemon `/sessions/spawn-managed {provider, cwd, resume:<source>,
fork:true, fork_before?:<user message uuid>}`): a NEW row id (never the
source's). "Fork before message U" keeps the history before U. Claude runs
`--resume <source> --fork-session --session-id <new> [--resume-session-at
<the nearest user/assistant entry up U's parent chain>]`; forking before the first message is refused, and so is a message absent from the source's visible history. The direct parent is often a `system` row (turn duration, hooks); a resume at one was refused live on 2.1.299 (`error_during_execution`), so those rows (and `attachment` rows) are skipped. Verified live on 2.1.299: forking before the 2nd of three turns resumed at the 1st turn's assistant entry (walking past `stop_hook_summary` and `attachment` rows), and the fork remembered turn 1 only. A `priority:"next"` message sent while IDLE keeps our uuid (verified live); only one steered into a running turn does not. `sessions.compact` while a turn runs is fine: `/compact` with `priority:"next"` ran as the command after the turn, keeping its uuid (verified live).
Codex bootstraps the new driver with `thread/fork {threadId:<source thread>,
lastTurnId?, cwd}` as request id 101 (same capture as `thread/start`); the fork
point (the turn before U's turn) comes from the LIVE source driver
(`SessionControlAction::ForkPoint`), so forking a Codex session from a message
needs the source running. The new session is seeded with the source's visible
history cut at the fork point.

Hub `launch.fork {sessionId, atMessageId?, label?}` (full tier, local only;
refused for a hub-qualified call and before launch readiness, like
launch.spawn) returns the launch.spawn receipt (`sessionId` of the new
session). It needs this hub's launch record for the source, and takes from it
provider, cwd, profileId, mcpItemIds, model and parentSessionId; never
manager, label (pass `label`), permission bypass, or a launch integration
(such sources are refused). The fork rides OUT OF BAND
(`SpawnCoordinator::fork_for` → `spawn_admitted(.., Some(ForkSource))`), so
launch.spawn's wire keys and the spawn-key registries are unchanged and no
launch.spawn caller can name a fork source. After routing the plan must be a
managed stream launch of the source's provider; the coordinator then sets
`request.{resume, fork, fork_before}` and `metadata.forkedFrom`.

**Conversations from outside Workspacer.** `sessions.outside {query?, cursor?,
limit?}` lists what plain `claude`/`codex` left in the transcript folders of
every account the hub knows (hub `src/services/sessions/outside.rs`: heads only, cached
by mtime+len, 5,000 newest). It leaves out print/exec/SDK runs, subagents, and
every id Workspacer has: launch records, `POST /history/known` (rows, live
sessions, Codex threads behind them). `launch.continueOutside {provider, id}`
continues one, always as a fork, never as a resume: `--resume <id>` and
`thread/resume` append to the original, and the original must keep its bytes and
mtime. The spawn payload's `outside: {session, transcript}` makes the engine
refuse anything but a fork of that file (`daemon/outside.rs`), and a Codex
without `thread/fork` is refused with "Update Codex". Codex gives a fork the
access its source ran with, unknown here, so a copy from outside always states its
own level, `ask` included (`providers/codex/adapter.rs`). Claude writes a fork's
transcript only with the first message, so a copy closed before that has
nothing to resume: the launch record keeps `metadata.forkedFrom.outside`, each
resume repeats it, and the engine copies the original again while the copy is
unwritten. A continued original is listed again once its copy is deleted unused
or once it changes after the copy was made. Codex's `archived_sessions` are left
out (`thread/fork` cannot find them). Both methods answer only this hub's own
callers with full access: no peer, triage or view scope.

*Claude Code deletes transcripts at start.* Every start of the CLI (2.1.x, also
`--print` and a control-only probe) removes transcripts older than
`cleanupPeriodDays` (30 unless set) under its config root, whoever wrote them, so
even `--fork-session` of an old conversation deleted the original. Only the last
`--settings` counts; they are not merged. So every launch carrying `outside` (the
fork, each redo, later resumes, pre-warms, a terminal resume) goes through
`outside::keep_originals`, which merges `cleanupPeriodDays: 36500` into its one
`--settings` (`init::keep_transcripts`: inline JSON stays inline, a file becomes
a new file in `claude-settings/`), and is refused (409) when it cannot. Managed
settings override `--settings`, so a policy file whose period the original is
about to pass (a day of margin) refuses the fork. A terminal resume is asked by
`outside`, not by the program's name; its settings always go in a file, and a
launcher that cannot hand them on (a shell, `cmd.exe` with an awkward path) is
refused. Limits: an ORDINARY Claude session, here or in a terminal, still cleans up
by the user's own setting and so may delete an old original later; overriding
that would override retention people chose. A policy from MDM or the
server is not seen. Workspacer's own background runs (`/oneshot`, the usage
probe, keep-warm, the provider check) carry the setting too: naming a new session can start one.
Opt-in check with the real CLI (no login or network needed):
`cargo test real_claude_keeps_an_old_original -- --ignored` in claudemon.

A copy counts as written only by its transcript on disk or a history copy to put
back (`outside::copy_state`, which first waits for `last_agent_gone`), never by
the engine's message count. One that went on (a tool call, a finished turn, a
transcript once copied) but has neither any more is refused, not started over. A copy whose
start failed (`note_failed_start` covers these forks only) is made again by the
next message; an ordinary fork is not, as it would start without its history.

Ask a fork (claudemon `POST /sessions/:id/ask-fork {question}`, hub
`lookout.askFork`, tool `ask_fork`; `providers/claude_stream/ask.rs`): a
one-shot, read-only fork of a RUNNING Claude stream session. The live driver
hands over its launch (`SessionControlAction::LaunchConfig`, with the model and
effort switched to since) so the fork's prompt prefix, and with it the cache
hit, is the session's own. Never remove tools or change instructions to restrict
it: refuse calls (an in-process `PreToolUse` hook plus `dontAsk`). It writes no
transcript, is not a session, and is not in usage reports. The embedded engine
gives this one command 210 s instead of `COMMAND_TIMEOUT` and runs it in the
provider lane.
Any other thread is answered by the hub instead: a one-shot model without tools
reads its stored conversation (hub `lookout/transcript.rs`), on Claude through
`POST /oneshot` with `report: true`, on Codex, Copilot, OpenCode and Pi through the
hub's `provider_utilities/reader.rs`, which takes no answer without proof that the
CLI had no tools. Codex is not forked: its read-only sandbox does not cover MCP
servers (see the 2026-12-24 learning).

## ACP client (`providers/acp/`) and configured ACP agents

One ACP client drives both Antigravity and every configured ACP agent.
`protocol.rs` is pure: version negotiation (send `protocolVersion: 1`; a reply
without one is v1; any other version ends the session with an error naming it),
`AgentCaps` from `initialize`, `session/update` translation, permission
parsing and replies, model/effort channels (`configOptions` or
`session/set_model`), the mode catalog and alias table, and stop-reason
notices. `driver.rs` is the live loop: one `Driver<P: Preset>` per session.
`sidecar.rs` maps a Workspacer session id to the agent's session id
(`~/.workspacer/antigravity-sessions/` or `~/.workspacer/acp-sessions/`, via
`harness_bin::home_dir`, so `HOME` wins as before).

Behaviour worth knowing before changing the driver:

- The launch's model and mode are compared with what the agent reports after
  `session/new`/`load`; `session/set_model`/`set_mode` is sent only when they
  differ. `TranslateState.current_model` is never seeded from the launch.
- The driver keeps the agent's starting mode (`ModeCatalog.initial`) and the
  live one. Ask maps to a `default`/`ask`/`normal`/`manual` alias, else back to
  the starting mode (`default_mode_fallback`), else it refuses with "restart
  the session". A starting mode that already skips approvals cannot be
  returned to.
- Instructions are armed on every `session/new` (fresh launch, resume that
  falls back to fresh, a replayed `session/new` during shim reattach) and never
  for `session/load`. A replayed `session/prompt` disarms them.
- Stopping a turn sends the `session/cancel` notification and answers any
  parked approval with `{outcome:{outcome:"cancelled"}}`; `Delivery::Now`
  during an approval goes through the same `cancel_turn` and resolves the card.
- `refusal`, `max_tokens` and `max_turn_requests` stop reasons become `CutShort`: a notice, and
  a `last_turn` that `failed` with the same words. Claude (`stop_reason` of the result) does the same
  (`providers::cut_short`): it is the turn's end there. Pi and OpenCode may go on after such a stop
  (Pi retries, or compacts and goes on; OpenCode's step can have a tool call), so they say it once
  they gave up: OpenCode at `session.idle` (`Taken::cut`), Pi over RPC at `agent_settled`, a Pi
  terminal once it says so to its terminal: Pi 1.12 writes OSC 7501 (`state=working|blocked|done|error|idle`)
  with `PI_PROGRAM_STATUS=1`, and is `working` through a retry's wait and a compaction
  (`pi::follow_status`). One that does not say: after 30 s without a new line (`GIVES_UP_AFTER`).
  Its file alone cannot tell: Pi writes `context_edit` before every retry, but also after a `length`
  stop it then rests on. Until then the row stays at work. A later good end in the turn takes it back.
  What ended so while no engine ran is not told. Over RPC, Pi before 0.80.4 has no `agent_settled` (and
  before 0.76 no `--session-id`, so it does not start here): such a turn is given up 5 s after an
  `agent_end` without `willRetry`, unless `compaction_start` or `agent_start` follows (`pi::Turn`,
  `SETTLES_WITHIN`). A prompt Pi refuses (no API key) is answered with only
  `{"type":"response","command":"prompt","success":false}`, in every version: a failed turn, or an error
  beside the one at work. The role instructions go with the next message then. OpenCode tells a failed answer and `session.idle`
  again after the end: an answer that is over is no work (`Taken::take`). Copilot's JSON
  output (1.0.129) does not say that a content filter ended a turn; at the token limit it goes on itself.
- An exit before the session started, or mid-turn, is an error that names the
  agent; the driver waits up to 500 ms for stderr before reporting it.
- `probe_session` is the short-lived handshake behind `/providers/*/models`.
  Its answers are cached and it drops stderr. `test_session`
  (`/providers/acp/models?…&test=true`, Settings' Test button) always starts
  the agent, waits `HANDSHAKE_TIMEOUT` and quotes the stderr tail, which may
  hold what the agent's `env` gave it: the hub asks it for the owner in person
  only (`launch/models.rs::may_test`), the engine refuses `test` over HTTP
  (`embedded::HostCommand`) and keeps it out of its log.

`acp_agent.rs` takes the agent from the host's resolver
(`EmbeddedClient::set_acp_agents`; the hub installs one that reads `acp.agents`
from live config), never from a request: `/providers/acp/models?agent=<id>`
carries only the id. It passes the Workspacer MCP facade and the question shim
as `{name, type: "http", url, headers: []}` only when the agent advertises
`mcpCapabilities.http`, and otherwise shows a notice that tools are missing.
Commands are argv only; relative commands (`./x`, `bin/x`) are refused, PATH
names, absolute paths and `~/` are allowed. Model catalogs are cached by
id, command, args and a hash of the env (never the values). Agents with no
catalog get one `default` row. Cost stays unknown unless the agent reports USD.
The reattach key is `("acp", "acp")`. Conformance tests:
`services/claudemon/tests/acp_conformance.rs` (a shell fake agent; `HOME` is a
temp dir under `CARGO_TARGET_TMPDIR`).

### ACP driver: reattach, handshake and limits

- The approval handling in force (`yolo`, canonical mode) is written to the
  session's sidecar by `Driver::set_permission`, and a mode switch is written
  before its `session/set_mode` goes out (`record_switching`). A reattaching
  engine reads both before replaying the journal, never answers a permission
  request during the replay, and restores the recorded handling in
  `finish_replay`; a replayed `set_mode` takes its yolo from the recorded
  pending switch, never from `run.yolo`.
- No recorded handling (`restored.live` is `None`: the sidecar is missing,
  corrupt, was never written, or predates the `permission` key) means Ask in
  `finish_replay`, recorded for the next engine, with a notice worded from
  the observed canonical mode (`restore_failed_notice`): "asks before each
  tool call" only when it is not `bypassPermissions`; in the agent's own
  bypass-alias mode it names that mode instead. The replay
  itself re-derives yolo from the journal (the bootstrap's
  `target.yolo || run.yolo`), so without this override a lost record reattached
  in the launch's Full access. Tests: `agent_shim_reattach.rs`
  `a_deleted_approval_record_reattaches_asking`,
  `a_cut_short_approval_record_reattaches_asking`.
- Sidecar writes (`sidecar.rs::update`): `0700` dir, `0600` temp file,
  `sync_all` before the rename, `tracing::warn!` on every failure. An
  unparseable record is salvaged (`salvage_string` for `acp_session_id` and
  the `agent` stamp, never `permission`), so a write after a crash keeps resume
  working.
- `wanted_mode` is the mode the latest `set_mode` asks for: a user switch
  compares with it, so Ask chosen while the launch's own switch is unanswered
  still goes on the wire, and the late launch answer does not repaint the mode
  (`user_switched`).
- `Preset::checks_protocol_version`, `resume_method` and `pinned_channels`
  keep Antigravity as its own client drove it (no version check, always
  `session/load`, always `set_config_option` for model and `thought_level`).
- `initialize` + `session/new` share a deadline
  (`Preset::handshake_timeout`, 45 s). While `Driver::loading` is set
  (`session/load`/`resume` in flight) the deadline is an idle clock instead:
  every agent line resets it to `Preset::load_idle_timeout` (120 s), and the
  load's answer restarts the 45 s for what is left of the start.
  `SpawnConfig::handshake_timeout_ms` overrides both, for tests. Agent lines go through `BoundedLines` (8 MiB stdout, 4 KiB stderr).
  `session/update` naming another ACP session is ignored. Approve picks
  `allow_once` only, else `cancelled` with a notice.

## Codex Persistent mode

Persistent mode is not a protocol flag. It is the reasoning-effort value
`persistent` (codex `ReasoningEffort::Persistent`; sent to the Responses API
as `"disabled"`). A model offers it when its `model/list` row lists it in
`supportedReasoningEfforts`, which `codex/models.rs` passes through untouched,
so the clients' effort pickers show it as "∞ Persistent". With it in force,
codex adds `<persistent_mode>` developer instructions to each turn: after the
answer the model keeps going (verify, follow up, wait) inside the same turn,
and waits with its interruptible `sleep` tool. It never widens the sandbox or
approval policy.

- `/persistent` (`codex/persistent.rs`): the driver intercepts it before
  `turn/start` (the app-server has no text slash commands) and sends a
  `thread/settings/update` effort switch. Alone it toggles; turning off
  restores the last non-persistent effort seen (launch effort, a client's
  switch, or codex's confirmed effort), else `medium`. `/persistent <prompt>`
  turns it on and sends the prompt. It leads the Codex composer menu.
- `sleep` item (`ThreadItem::Sleep {id, durationMs}`): `item/started` gives
  `AgentUpdate::Resting(Some(ms))` plus a `sleep` ToolUse; `item/completed`
  gives `Resting(None)` plus its ToolResult. New input ends a sleep early.
- Row field `resting_until` (unix ms, omitted when not resting; hub alias
  `restingUntil`): set by `SessionStore::set_resting_until`, cleared on
  `Idle`, on every managed turn end (`set_managed_mode` to Input) and at
  session end. The mode stays `responding`. Clients show "Resting · next
  check in …" and treat a past value as not resting.
- Plan-mode turns stamp the plan preset's effort on `turn/start`
  (`extras::stamp_turn`), so Persistent does not apply to plan turns.
