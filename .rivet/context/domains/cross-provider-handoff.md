---
title: Cross-provider agent handoff (brief authoring + successor spawn)
tags: [handoff, cross-provider, claudemon, tui, agent-spawn, session]
related_paths:
  - "services/hub-rs/src/services/sessions/live_controls/handoff.rs"
  - "services/hub-rs/src/services/sessions/live_controls/summary.rs"
  - "services/hub-rs/src/services/shell/provider_utilities/completion.rs"
  - "services/hub-rs/src/services/sessions/live_controls.rs"
  - "apps/native/src/launch/handoff.rs"
  - "apps/native/src/controller.rs"
  - "apps/native/src/ui/launch/handoff.rs"
  - "apps/native/src/dev/fixture_hub.rs"
  - "services/claudemon/src/session/handoff.rs"
  - "services/claudemon/src/daemon/api/handoff.rs"
  - "apps/tui/src/claudemon.rs"
  - "apps/tui/src/bus.rs"
  - "apps/tui/src/app/input/pickers.rs"
  - "apps/tui/src/keys.rs"
owner: Damien Touchette
last_reviewed: 2026-12-22
---

# Cross-provider handoff

## What a handoff establishes

This flow prepares a Markdown brief and starts a successor in the source working
directory. It can also keep the same provider with a fresh context. It does not
mutate a running session into another provider, terminate the source, or transfer
Fleet Manager journal/task/worker ownership. See
[manager recovery](session-lifecycle.md#manager-lineage-and-restart-recovery)
for that separate transaction.

Provider-neutral history does not imply every legacy adapter is a valid launch
target. Workspacer admits Claude, Codex, OpenCode and Copilot; normal launchers
reject Pi even though raw daemon code retains it. A persisted path must be
readable on the successor's host; returning a path is not a cross-host file copy.

## Mechanical brief

`services/claudemon/src/session/handoff.rs` is the deterministic builder shared
by REST and bus callers. `POST /sessions/:id/handoff` validates the session ID,
reads cached/tailed conversation items, and returns `{ok, markdown, path}`.
Stopped sessions can work if their conversation remains available. A session
whose agent is still starting has recorded nothing yet: the brief then takes the
message it was launched with from `SessionStore::first_message`. 404 means that
neither this session nor any it continues has a conversation; invalid ID returns 400; persistence failure returns
500. `no_persist=true` returns Markdown with a null path. Ordinary desktop/TUI
callers request persistence.

The builder includes metadata when session state exists, up to 25 recent user
requests clipped to 240 characters each, file classifications, and a recent
exchange. Tool-name/path heuristics classify files; they are not a verified
filesystem diff. Edited paths are removed from the read-only bucket, with up
to 40 displayed paths per bucket.

The exchange walks newest-first then renders chronologically. The most recent
assistant text gets a 5,000-character cap; other text gets 1,600, tool detail
200. Successful tool results, usage and command output are omitted; errored
results keep a marker and only the latest nonempty plan is retained. The overall
10,000 budget uses rendered **byte length**, despite the source's character
wording, and is soft: the first included block may exceed it.

Files live under the host home directory's `.workspacer/handoffs`, named with
second-resolution timestamp and the first eight session-ID characters.
Writes truncate (mode 0600), so repeated same-name writes can replace one
another; do not treat these filenames as immutable request identities.
Delete from History removes a session's briefs and transcripts here: `forget`
finds them by that name and the brief's source line.

A persisted brief names `<same stem>-transcript.md` beside it
(`build_transcript`): every retained message uncut, one line per tool call, no
tool output or reasoning. It is bounded only by what the daemon retains (5,000
live items; 2,000 items / 8 MiB for a Claude transcript replayed from disk). `no_persist` briefs
name none, so the summary and agent tiers' files do not either, except through
their mechanical fallback.

`earlier: [ids]` (oldest first) puts the sessions this one continues in front of
it. The hub fills it for all three tiers by walking `continuesFrom` in launch
metadata (`earlier_sessions` in `live_controls.rs`); without it a second switch
(Claude → Codex → Claude) handed on only the middle session. A later part's
takeover message (`workspacer_kernel::TAKEOVER_LEAD`) is dropped unless the part
before it could not be read. Direct REST callers (a TUI without a hub) send no
`earlier`. `tests/local_spawn.rs` covers the hub-to-daemon path.

## A provider switch ends its source

Native's model-menu switch (`Request.switch`) runs one agent per conversation.
A source at its prompt is ended after the successor starts, so a failed launch
costs nothing. One in any other live mode (mid-turn, waiting on a card,
background work) is ended first: brief, SIGTERM, wait for the hub to report it
stopped, brief again, then spawn
(`Backend::handoff_brief_ending_source`). The first brief proves one can be
written before anything is stopped, and stands in if the second fails.

## What moves with a switch

`launch.spawn {continuesFrom}` moves what belongs to the conversation, in the
hub, for any client (`sessions/service/carry_over.rs`, called by
`SpawnCoordinator` through `set_carry_over` once the start succeeded): the
linked pull request, the references, the queue, the recorded tasks, then the
parent and the children in one write. A start that fails never gets there. A
store that refuses makes the earlier moves be taken back, and the receipt says
`carryOverError`; the successor still runs.

- The launch takes `jobId`, `resultSchema` and (same folder) `projectCwd` from
  the source's record, and the escalation contract when it has a parent. The
  parent is **not** put in the launch's params: it would apply
  `childFullAccess`, lineage grants and the account choice of a child.
- The queue waits for the takeover turn to end, then goes out. An armed
  "continue at the reset" is dropped; a pause the user set is kept.
- The parent is told the new id by a hub message (`tell_parent`), retried while
  it takes none. A source ended mid-turn may have been reported as stopped
  before that. A resume repeats `continuesFrom` from the record and moves
  nothing. A source on a linked machine is left alone.
- A job's run follows the successor; an ended session gets 30 s for one
  (`jobs/follow.rs`, `SWITCH_MS`).
- Unsent text and attachments are the app's: `Workspace::carry_draft` moves
  them on a `handoff_receipt` with `switched`.

A usage limit (`handoff::limited`) makes the limit card switch in place at
once, and the handoff page default to the mechanical brief and switch.

## Agent-authored brief

The deleted Electron app's `agentHandoff.ts` and the Rust hub's
`services/hub-rs/src/services/sessions/live_controls/handoff.rs` (dispatched from
`live_controls.rs`; the Go `agenthandoff.go` is historical) both ask the source
to write a six-part brief and poll for up to 150 seconds at one-second intervals. Sending failure,
a source whose turn ends in an error (or that stops) after the request, or the
deadline triggers the mechanical fallback, with `fallback=true` on success.
Directory creation errors occur before this fallback path and can reject the
operation. The source needs to accept a turn; the mechanical fallback does not.

The implementations differ: TS uses a timestamp/session-prefix filename and
`stat` size; Rust uses a timestamp/random-nonce `-agent.md` name in a 0700
directory, a nonempty regular file via `symlink_metadata`, and returns
`ok:false` (not an error) when the fallback yields no path. The historical Go
owner validated a narrower alphanumeric/dash/underscore ID, uses a
nonce filename, honors context cancellation, and requires a nonempty regular
file via `Lstat`. Go cancellation returns the context error rather than falling
back. Neither completion check validates all six sections or proves writing
has finished. A bus caller's timeout may also expire before the service's
150-second wait; do not equate that timeout with a cancelled source-agent turn.

## Summary brief (cheap model, for cold sessions)

`launch.handoffSummaryBrief` (`live_controls/summary.rs`, hub-rs only; no
desktop or TUI caller yet) exists so a paused session whose prompt cache has
gone cold is never resumed just to describe itself. Params `{sessionId}`. The
hub fetches the mechanical digest with `no_persist` (failure → `ok:false`, no
model call), the newest 300 conversation items (optional enrichment), and
renders a prompt: digest clipped to 16k chars, tail newest-first within 28k
(latest assistant text 6k, others 3k, tool calls one line, successful tool
results/command output/usage omitted, only the latest plan), whole prompt
≤48k chars (~12k tokens), with credential-shaped strings (sk-/ghp_/AKIA/PEM
keys…) masked. The writer is the title target (`agents.autoTitle`: the
session's harness unless one is configured, Haiku for Claude) via
`provider_utilities::Service::summarize_handoff` → `completion::oneshot`
with `Limits::BRIEF` (90 s, tool-less: Claude goes through claudemon
`/oneshot` with `no_tools`, whose prompt cap is now 64k chars). The whole
model step has a 100 s deadline; the method's server budget is 150 s
(`protocol::provider_timeout`, federation 145 s). The titles' `enabled`
switch does not apply. Output is unwrapped from a fence, rejected when under
120 chars or refusal-shaped, top headings demoted, and written create-new
(0700 dir) as `<ts>-<nonce>-summary.md` with the digest appended. Success:
`{ok:true,path,summary:{provider,model}}`. Any failure/timeout/refusal/write
error persists the mechanical brief and returns `{ok,path,fallback:true,
error:<plain reason>,summary?}` (no `summary` on deadline). Registered in
`contracts/backend-capabilities.json` (`full` + `currentAdditions`),
regenerated `brain-capabilities.json`, relay `FULL`, and the desktop
capability fixtures, like `fs.compareWrite`.

claudemon's `POST /sessions/:id/handoff` now reads the conversation through
the same `retained_conversation` helper as `GET /conversation`, so a stopped
Claude session whose live log was released hands off from its transcript
(previously a 404), and a Codex rollout is replayed.

`launch.handoffBrief` and `launch.handoffAgentBrief` are bus methods; desktop
preload exposes the corresponding `claudeHandoff*` methods. The headless rich
tier exists now; older comments describing it as desktop-only are obsolete.

## Native successor flow

The GPUI client's header arrow (`open-handoff`) and Session details offer
"Continue with…" on every session, running or stopped: Codex after Claude, Claude
after any other (`handoff::target`), and on the page any other agent native
launches start, configured ACP agents included (`Workspace::handoff_others`).
A linked machine's session goes on on that machine: `federation::route` sends
the brief and the `launch.spawn` that names it (`accountFrom`,
`continuesFrom`) there. Its custom agents are not known here, so only the
built-in ones are offered. Session details also offer
"Start fresh from a summary…" (`Workspace::start_summary_handoff(&Session)`,
the entry other UI wires buttons to): the same page with a SAME-provider
successor (`handoff::own`, `extras.handoff_fresh`; none for a provider native
does not launch) and
`Brief::Summary` preselected; it selects an unselected session first and
opens when the selection lands (`extras.summary_pending`). The page toggles
between the two successors; Summary is the default brief for stopped sources
and fresh starts, Agent stays the default for live cross-provider handoffs and
is refused for ended agents. The source is never resumed or archived. `apps/native/src/launch/handoff.rs`
holds the rules: Fleet Manager rows (`isWakeTarget`/`isFleetManager`, projected
as `Session.wake_target`) are refused with a pointer to manager replacement;
access carries the source's `livePermissionMode`/`settings.permissionMode`
(bypass↔yolo kept, a Codex sandboxed level kept for Codex, anything the target
lacks → Ask, never the wider device
default); model/effort start on the target's catalog defaults. The page reuses
the New Agent pickers like Change model does, scoping the Codex catalog to the
source folder, and checks `launch.providers` (no test request) to disable a
missing target. Continue is the page header's trailing action, so it stays on
screen in short windows; progress and failures render above the cards.

`Command::Handoff` in the controller calls the brief method (180 s client
budget for the agent tier), then normal `launch.spawn` in the exact source cwd
with no message. The takeover prompt (desktop wording) reaches the successor's
composer via `SpawnReceipt.unsent_message`; nothing is sent for the user. One
handoff per connection: concurrent requests, launches and validation failures
produce a `handoff_receipt` instead of being dropped. A launch failure names the
brief left behind and never sets the New Agent form's spawn error. Success copy
leads with `Handoff ready:` (green via `notice_tone`) or `Handoff ready with a
fallback brief:` (deliberately a warning). The source is never signalled, but
the agent tier does submit one instruction turn to it, so copy says the source
"stays available with its history", never "unchanged". The brief and the successor
are always on the source's own machine. Tests: `src/launch/handoff.rs` units,
`src/ui/launch/handoff.rs` UI, and `tests/protocol.rs` `handoff_*` against a fake bus.
`native-harness serve --rich-transcript` answers both brief methods with a
fixture path (its spawn is fake), so the whole flow can be captured in a private
Xvfb: demo-0000 (Claude) shows the Codex-missing state, demo-0001 (Codex) the
normal one. No live Claude/Codex handoff was run for this flow.

## Provider switch inside one conversation (native)

The title chip's model menu offers the session's own harness and, when
`handoff::target` allows (live, not a Fleet Manager), the usual other one. A pick there builds `handoff::switch(source, successor)`: a
`Request` with `switch: true`, `Brief::Mechanical` (instant, no model call),
the source's cwd and label, carried access, and
`NewSession.continues_from = source`. After the brief, the controller puts
`successor_prompt(path)` into the launch's `message` (sent, not staged),
spawns with `continuesFrom`, then ends the source with `sessions.signal
SIGTERM` (`EndSession`). The notice reads `Switched to <Provider>: …`.

`continuesFrom` is a plain string param in `spawn_plan::resolve`, copied to
launch metadata (agent-launches.json, survives restarts), refilled on
resume, and published through the `Lifecycle::enrich` allowlist. Unlike
`parentSessionId` it adds no escalation contract, no `childFullAccess`, and
no wake routing. Native reads it into `Session.continues_from`;
`shell::navigation::continued` hides a continued session from the sidebar,
and `earlier_ids` walks the chain oldest first, keeping an earliest part
the roster no longer lists. `ConversationRequest::Earlier` reads each
part's newest 400 items into the `earlier` slot. The timeline draws them
above the session's first row, each part followed by a `provider-switch-row`
divider, and hides a `You` row that starts with `TAKEOVER_LEAD`. A context
switch on the same provider is a separate thing: claudemon's `model_switch`
item (`ConversationItem::ModelSwitch`, pushed by `post_model` for managed
sessions once the provider accepts; a Claude PTY gets its `/model` card).

## Desktop and TUI successor flows

`HandoffDialog.tsx` collects provider/model/effort/permission settings and brief
type, starting from source-session values. Unsupported permission modes fall
back to the target's offered mode; bypass-family intent is translated. Provider
visibility is filtered by detection, with source-provider retention; final
launcher admission remains authoritative.

`ClaudePane.tsx` obtains the brief, logs failure/fallback, then emits
`AGENT_HANDOFF_EVENT` with path, cwd and chosen settings. App requires provider,
path and cwd and calls normal `spawnAgent` with a takeover `initialPrompt`.
That prompt prefills the desktop composer for review. The empty-state treatment
currently recognizes the literal phrase `handoff brief at `; preserve that or
replace it with an explicit signal when changing the prompt.

`apps/tui/src/app/input/pickers.rs` probes offered providers, requires cwd and
refuses remote-owned sessions. Its handoff uses the mechanical tier through
`Driver::handoff` (bus when connected, direct REST otherwise). Claude targets
require a default/first profile and receive an unsent composer seed. Managed
targets spawn and then receive a separate `Driver::message`; that call's result
is currently ignored. A successful spawn/toast therefore does not prove prompt
acceptance. This is distinct from atomic first-message-in-spawn entry points.

Failed successor creation can leave an unused brief. Neither frontend rolls
back all prior steps as one transaction. Tests cover the deterministic builder,
API validation and headless fallback; dialog tests cover chosen launch settings.
No live-provider authoring or cross-host file transfer is claimed by this audit.
