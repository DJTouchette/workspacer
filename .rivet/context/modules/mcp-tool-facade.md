---
title: MCP Tool Facade
tags: [hub, mcp, agents, authentication, plugins]
related_paths:
  - "services/hub-rs/src/mcp.rs"
  - "services/hub-rs/src/mcp/ui.rs"
  - "services/hub-rs/src/mcp/browser.rs"
  - "services/hub-rs/src/mcp/boards.rs"
  - "services/hub-rs/assets/mcp-tools.json"
  - "services/hub-rs/assets/mcp-help.json"
  - "services/hub-rs/src/services/launch/session_facade.rs"
  - "services/hub-rs/tests/mcp.rs"
  - "apps/native/src/shell/ui_requests.rs"
  - "scripts/mcp-catalog.py"
owner: Damien Touchette
last_reviewed: 2026-11-14
---

# MCP Tool Facade

`services/hub-rs/src/mcp.rs` exposes the Rust hub capability bus over `/mcp`
and `/sse`. The Go facade (`services/hub/cmd/mcp`) is retired and exists only
in the pinned historical checkout. The facade is an adapter: tools forward
calls to the hub's own services, in the native app's embedded backend and
under `workspacer serve` alike. `/health` reports the exact service, listen address, hub URL,
hub connection, and initial plugin-catalog readiness.

## Catalog

The catalog is `services/hub-rs/assets/mcp-tools.json`, keyed by scope: 136
operator tools, 20 triage, 12 view (`scripts/mcp-catalog.py --check`, `make
check-hub-mcp-catalog`). Help text is `mcp-help.json`.

Every tool is either marked `annotations.readOnlyHint: true` in
`mcp-tools.json` or listed in `CHANGES` of `scripts/mcp-catalog.py`; the
generator refuses one that is neither. Claude Code runs calls to marked tools
side by side and all others one at a time. A tool that changes something with
only one of its arguments is not read-only (`ticket_proposals` withdraws,
`browser_logs` clears, `browser_screenshot` scrolls to a ref).

Claude Code hides MCP tools behind its ToolSearch, which costs a request. The
Lookout's credential carries `lookout: true` (`session_facade.rs`), and its
`tools/list` marks the few tools it uses all the time (`LOADED` in
`mcp/assistant.rs`) with `_meta["anthropic/alwaysLoad"]`. Nobody else's does:
each such schema is in every request of the session, so `spawn_agent`,
`send_message` and `close_session` are shown to it in a short form (calls are
still checked against the whole schema). The Fleet Manager and worker tools are
not offered to it at all (`HIDDEN`). Its `close_session` first stops a session
it started (the answer then says `daemon: "stopped"`, where the close itself
found it "already-ended"); for anyone else, and any other session, one at work is
refused. With `hub` both happen in `Origin::controlling` instead, since a
linked machine cannot tell who calls.

`chat_schema` (`mcp/chat_schema.rs`, every tier) asks the hub nothing: it tells
`contracts/schemas/chat-item.schema.json` in short, and a test keeps the list of
kinds within 3 KB and one kind within 1.5 KB. `get_conversation` with `kinds`
takes those names, which are the stored ones: `assistant_notice` and
`assistant_questions` apart from `assistant_text`, as which both are sent. The
engine filters and counts `limit` (50 unless given) in what matches, and its reply
names the `kinds`. One without them is of an older linked machine: the facade then
sorts the page itself and says that older items were not looked through.
With `changedFiles` the same tool calls `sessions.changedFiles` and gives its
answer as it is. Of an empty chat (`seq` 0) that method does not say that there is
none, or that it could not be read, so the facade reads the chat too and adds
`deleted` or `never_written`, or fails as that read does. The method knows no subagents, so
`agentId` is refused; a subagent's chat is imported and has no `file` items, only
its tool calls. An older linked machine has no provider for it, or answers a
view or triage link that it is outside the scope: the facade says "older" for both.

The pull request tools (`mcp/pull_request.rs`) act on the caller's own
session unless `sessionId` names another. `create_pull_request` (operator)
calls `pr.create` with a 180 second timeout, in the session's own folder
unless `cwd` is given, and links the result as the agent's (`source:
"agent"`), so it never replaces a pull request the user linked. Refusals
(detached HEAD, default branch, nothing ahead) come back before anything is
pushed.

An agent's CLI must outwait the hub, or it reports a failure for a launch that
then happens. Claude Code gives an HTTP server 60 s per request unless its entry
says otherwise, so each provider's `workspacer` entry carries
`workspacer_kernel::AGENT_TOOL_SECONDS` (Claude, Copilot and OpenCode as
`timeout` in ms, Codex as `tool_timeout_sec`). The test
`an_agents_cli_waits_longer_than_any_tool_takes` in `mcp.rs` fails when a tool's
budget grows past it; add a tool with a wait of its own to its list.

`list_hosts` (`mcp/hosts.rs`, operator) reshapes `queue.targets` for an
agent choosing where to spawn: its rows' `hub` and `cwd` are `spawn_agent`'s
arguments, and an unknown reading is left out rather than sent as null.

The ticket tools (`mcp/tickets.rs`, operator) change nothing: `get_ticket`
calls `tickets.get` for `key`, or for the only ticket in the calling
session's `sessions.references`, and `search_tickets` calls `tickets.search`.
They bound what they return and put a notice in front of it that ticket text
is external information, not instructions. `propose_ticket_change` stores a
proposal (`tickets.propose`) that only the server's owner can approve
(`tickets.approveProposal`, no tool), and `ticket_proposals` lists the
session's own. `admission::sanitize` takes the session from the token.

The browser tools (`mcp/browser.rs`, operator) drive the calling session's own
built-in browser (`docs/architecture/browser.md`): `browser_open`,
`browser_snapshot`, `browser_act`, `browser_screenshot`, `browser_logs`,
`browser_evaluate` and `browser_close`. `callerSessionId` comes from the
credential, and a client that is no session is refused. They answer short text
rather than the bus's JSON, with the notice about external information before
anything a page wrote (its title too). `browser_screenshot` answers an MCP image
block and a caption: `call_tool` sends a tool's own content blocks
(`Answer::Blocks`) as they are, and every other tool's JSON as text. A picture
over 5 MB of base64 is refused with what to do instead, since a block that
the model's API rejects would end the agent's turn.

The board tools (`mcp/boards.rs`, operator) make a page for the user
(`docs/architecture/boards.md`): `board_image` adds a picture from a file
or from the session's browser, `publish_board` publishes, `read_board`
reads one back, or lists them with the user's own rules. They answer short
text; the native chat card reads the `published`, `id:` and `title:` lines of
`publish_board`, so keep those. How to write each kind is the bundled
`boards` skill (`assets/skills/boards/`), which all three roles get.

The memory tools (`memory_note`, `memory_recall`, `memory_forget`) are listed
only for a session whose credential carries the
[shared memory](project-memory.md) (`Identity.memory`, `offers()` in `mcp.rs`).

`open_guide` and `open_plugin` were removed: the panes they opened do not
exist in the native app. `mcp/ui.rs` maps the remaining UI tools to bus topics
(`focus_agent`, `open_pane`/`open_browser`, `open_spawn_dialog`,
`run_ui_action`) and forwards only each tool's documented keys. The
descriptions of `open_pane`, `open_browser`, `run_ui_action` and `notify`
describe native behaviour: `open_browser` offers the person an `http(s)` page,
which they open in the app or in their own browser (`browser_open` is the agent's own); `open_pane` names the views the app has;
unknown pane types and action ids show a notice and do nothing. What the
native window does with each request is in `apps/native/src/shell/ui_requests.rs`.

`notify` reaches clients as a `notifications.posted` event when no host claims
`notifications.post` (see
[shared desktop services](headless-desktop-services.md)).

## Rust wire compatibility

The rmcp 3.5 adapter advertises MCP `2026-07-28` as well as older revisions.
Its default `server/discover` includes cache hints, but its default list result
types omit them. The facade explicitly supplies `ttlMs: 0` and
`cacheScope: "private"` for tools, prompts, resources and resource-template lists.
Tool catalogs depend on caller scope and live registrations, so they must not
be shared between identities. Unsupported resource reads remain RPC errors.

`services/hub-rs/tests/mcp.rs` exercises real authenticated HTTP requests for
modern discovery/list metadata and all list families, plus tool calls and
view/operator filtering under `2026-07-28`, `2025-11-25` and `2025-06-18`.
The release bundle smoke additionally checks actual modern and legacy
`tools/list` replies: `/health` alone did not catch Claude Code rejecting every
tool when the modern cache fields were missing. A working native-app session
does not prove it negotiated the same version or connected to the same facade.

## Spawned-agent contract

When a healthy facade is available for injection, supported Workspacer-spawned
agents receive its ambient operator tool surface and every enabled plugin tool. `toolScope`, `pluginTools`, profile-grant
and yolo-grant fields remain accepted only for mixed-version compatibility and
do not narrow or widen that surface. Pi is not admitted because its CLI has no
MCP bridge.

Each session still receives a unique bearer (`session:<id>`) in `tokens.json`:
an Authorization header for Claude or `?t=` for URL-only clients. The bearer is
identity and lifecycle revocation, not a grant selector. Manual/remote clients
may independently mint view/triage/operator/provider credentials with
`workspacer token create`; those tiers remain enforced.

Readiness is checked before minting or injecting a bearer. An owned Rust facade
is verified through its runtime handle, exact bound MCP address and internal
launch readiness. Legacy external-facade mode requires HTTP200 plus matching
service, bind, expected hub, `hubConnected`, and `pluginCatalogReady` on every
launch; health probes carry no bearer and follow no redirects.

A configured but unverified Rust facade refuses launch before minting. This is
an explicit change from the retired Go brain's omit-and-continue fallback.
Deliberately disabled facade mode remains supported and does not invent a URL
or credential. Failed checks are not cached, so later healthy preparation can
recover. See `services/hub-rs/src/services/launch/session_facade.rs` for these distinct
ownership modes.

## Supervision

The Rust backend owns the facade listener in the same runtime as the hub, in
the native app and under `workspacer serve`; there is no separately started
facade process or Go brain. The native default install prefers port 7897 for
it and saves the port it got (`config/mcp-port`), because agents keep the MCP
URL they were launched with and some outlive the app. In the deprecated
Electron app, `mcpFacadeDaemon.ts` adopts an exact healthy external facade or
owns a local child, with generation-fenced restart timers. Per-launch readiness and generation-bound credentials remain required
after initial startup.

## Authentication and plugins

Credential-less access defaults to `deny`; `facade.untokenedAccess` may
explicitly opt a hand-configured local client into view or operator. A present
unknown/revoked token is always 401. Enabled plugin tools are ambient in spawned
agent catalogs. The facade waits for the initial catalog before readiness and
polls later changes; clients caching `tools/list` may need to reconnect.

## Key tests

- `services/hub-rs/tests/mcp.rs`: authenticated HTTP requests, protocol
  revisions, scope filtering.
- `services/hub-rs/src/mcp/ui.rs` unit tests: UI tool to topic mapping, and
  that `open_guide`/`open_plugin` map to nothing.
- `apps/native/src/shell/ui_requests.rs` unit tests: what the native window accepts.
- `mcpFacadeDaemon.test.ts` (Electron only): exact adoption/readiness and
  stale-restart race.
- The Go facade tests (`facade_test.go`, `auth_test.go`, `tiers_test.go`,
  `plugins_test.go`) are in the historical checkout only.

## Settling a Pending request

`approve` and `answer` (`src/mcp/pending.rs`) refuse a call without `requestId`
while the session's snapshot has a `pendingRequestId`. The bus methods still take
one without (older clients leave it out) and settle whatever is on screen, which let
an agent's second approval land on a command it had never read. The refusal does not
hand the id out: the agent must read the request it belongs to. Requests with no id
(a terminal Claude's hook) pass as before. Staleness is the engine's to refuse
(409 `stale_card`), except for answers typed into a terminal, which the
`sessions.answer` handler checks. Lone `text` is sent as `answers` plus
`answerKinds: ["text"]`, because the engine reads a numeric `text` as an option.

`list_agents` rows are the bus rows after `agent_rows.rs::compact`: no ended
sessions, no snake_case twin of a camelCase field, nothing empty. `fleet.list`
itself is unchanged for the phone.

## Outbound identity delegation

A dedicated scoped operator token used by a facade does not automatically gain
permission to assert another local session’s identity. The bus’s
`mayAssertLocalSession` requires local control-plane provenance or explicitly
provisioned facade authority and still excludes revoked/plugin/federated callers.
`workspacer token facade-authority` provisions that bit for a dedicated service
label; it does not grant authenticated-host-only administration or let a session
bearer self-promote. Keep inbound session authentication and outbound delegation
checks separate when diagnosing connected-but-refused tools.

## Which sessions an agent can read

The app's `@` menu offers sessions by these rules (`apps/native/src/workspace/session_mentions.rs`):

- A session's own credential may call `get_conversation` with `hub: <peer>`, one hop.
  What a linked hub is itself linked to is not known here.
- A stopped session reads back whatever its provider, from its saved chat.
- Pi gets no facade and the hub starts no OpenCode. A session whose tools must ask
  (`settings.toolsAsk`) gets one only on Claude and Codex. An ACP agent gets the tools only when
  it says it takes HTTP MCP servers; the engine logs that and no row reports it.
