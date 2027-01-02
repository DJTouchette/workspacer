---
title: Session Lifecycle
tags: [sessions, state, snapshot, lifecycle, clear, manager, providers, subagent, liveness]
related_paths:
  - "services/claudemon/src/session/state.rs"
  - "services/claudemon/src/session/snapshot.rs"
  - "contracts/schemas/session-snapshot.schema.json"
  - "services/claudemon/src/session/store.rs"
  - "services/claudemon/src/session/store/*.rs"
  - "services/hub-rs/src/services/sessions/roster.rs"
  - "services/hub-rs/src/services/sessions/session_open.rs"
  - "services/claudemon/src/daemon/history.rs"
  - "services/claudemon/src/session/checkpoints/*.rs"
  - "services/claudemon/src/daemon/api/checkpoints.rs"
  - "apps/native/src/sessions/checkpoints.rs"
  - "apps/native/src/ui/sessions/turn_changes.rs"
owner: Damien Touchette
last_reviewed: 2026-12-22
---

# Session Lifecycle

## State owners and projections

Claudemon’s `SessionStore` owns runtime session state and transport plumbing.
`session/store.rs` is the facade; its parts live in `session/store/`:
`registry` (rows, generations, hydrate, aliasing, teardown, ghost sweep),
`hooks` (hook gate, ingest, status line), `pty` (`PtyHub`), `messages`
(submission, queue, verify ladder), `pending` (the pending funnel and
model-selection epochs), `channels` (`ManagedChannels`), `account_usage`
(`AccountUsageCache`) and `lifecycle` (managed lifecycle, driver row writes,
subagents, background tasks, idle shutdown). Drivers write row fields only
through intention-named methods (`set_goal`, `set_thread_name`,
`set_windows_sandbox`, `record_subagent_artifacts`, …); there is no public
closure hatch over `SessionState`.
`SessionState` carries mode, pending decisions, provider/transport, usage evidence,
plan and subagent state. Claude PTY hooks drive its hook state machine; managed
adapters drive their session modes through the provider apply layer. Hooks may
enrich managed sessions without taking over their mode or pending decisions.

`SessionState` is not a wire type. Clients see `session::snapshot::SessionSnapshot`,
built by `SessionSnapshot::from_state(&state, Some(&usage))` (plus `with_usage`,
`with_archived` for REST rows). It is the only published form: `GET /sessions`
(default and `state_only` rows), `GET /sessions/:id` and the `/events`
`session.update` frame (`SessionUpdateFrame`); the embedded client goes through
the same router. `SessionState` and the in-process `SessionUpdate` have no
`Serialize`. Nothing persists `SessionState` through serde (SQLite stores
`HistoryFacts` columns); its `Deserialize` and `#[serde]` attributes serve only
the watch TUI decoding published rows. A new `SessionState` field must be added
to the DTO or to the internal list in `snapshot.rs`'s
`every_state_field_is_published_or_declared_internal`. Routes publish through
`SessionSnapshot::to_value`, whose sorted map is the wire key order. The shape is
pinned byte for byte by `contracts/schemas/session-snapshot-cases.json` and
described by `contracts/schemas/session-snapshot.schema.json`.

The desktop `claudeSessionStore` combines hooks, daemon state, conversation and
status-line observations into a richer snapshot. The full-scope brain maintains
its own projection for headless clients. Neither projection is an identical copy
of the daemon model. Renderer `status`/`ambientState` and daemon `SessionMode`
are different vocabularies; use their existing mapping functions.

The desktop store’s `ClaudeSessionSnapshot = Omit<ClaudeSessionState, never>`
omits no fields. Object spreading is not field redaction. Snapshot getters
explicitly detach pending payloads; publication uses a compact background
snapshot plus full detail for watched sessions.

## Spawn, resume, and teardown ownership

Launchers pre-register a pinned session ID and metadata before runtime events
arrive. The daemon also uses execution-engine admission and durable generation
identity; see [agent spawning](agent-spawn.md).

A resume can reuse the same session ID. `register_spawn` revives a stopped row
to Unknown and clears prior pending state before the new hook arrives. A late
teardown from the old process must not remove its successor:

- `claim_generation`/`owns_generation` fence release, failed-spawn cleanup, and
  managed deregistration. An unclaimed ID is treated as owned for cleanup;
  an existing mismatched generation is not.
- `reap_pty_owned` compares the PTY handle identity before removing its registry
  slot, while still reaping the caller’s own child.
- Desktop eviction timers are cancelled by restart/pre-registration signals and
  re-check that the session is still ended before evicting it.

`release_spawn` removes live plumbing but retains a stopped state row for
history. `drop_pending_spawn` removes the failed setup’s row and aliases pointing
at it. Aliases are therefore not uniformly permanent; preserve the difference
between failure cleanup and retaining a previously used session.

Claude in a terminal has a new session id after a `/clear` or `/resume`. Whose a hook
is, its address says: `?terminal=<session id>`, in the settings of that launch alone
(`init::launch_settings`, `SessionStore::session_in`). Never guess it by folder: two
terminals, or a Claude started by hand, share one. A teammate that Claude starts with its
own settings is a session of its own (`SessionStart` with source `startup`, another id).
The hooks of a terminal that an earlier release launched lack the address: they are of the
terminal whose transcript they name, and a `/clear` there is followed only while exactly one
terminal in the folder has just ended its conversation (`terminal_of`); otherwise it gets a
row of its own.

`claudemonSessionClient.verifyAttachTarget` reports a stopped target as exited
but keeps the viewer stream, allowing a later life of the same ID to reappear.
A 404 tears the viewer down. `exitNotified` prevents duplicate exit banners.
A stopped retained row, an absent row, and an unreachable daemon are distinct.

## Model changes, live and paused

A running session's `sessions.setModel` goes to the daemon's driver. One whose
process has ended has no driver (the daemon answers 409/404), so the hub keeps
the pick in the launch record (`Lifecycle::note_next_start`), shows it on the
row, and answers `disposition: "next-start"`; `sessions.setEffort` does the
same. Whatever resumes the session (native composer, the hub's auto-resume, a
phone) inherits it through `resume_selection`. A session this hub never
launched has no record and is refused. Access modes are still live-only.

Both paths rewrite the record's `launchSelection` (identity, window, effort),
not only `settings.model`: a resume or fork reads the window and identity from
there, and a stale one pairs the new model with the old model's. The record's
`settings.model` is the launch spelling (`opus[1m]`) while clients name the
identity (`opus`), so `resume_selection` matches either. An accepted `model` +
`modelIdentity` + 1M request may spell `model` bare;
`normalize_model_input` adds the marker.

## Message delivery

`submit_message` accepts live-session messages immediately or queues them during
cold start, active work, or a pending dialog. Stopped sessions reject; missing
plumbing, disconnected wrappers, and queue exhaustion have separate responses.
The PTY settle/verify pipeline uses `FLUSH_DELAY_MS = 300`, `input_since`, and
`client_input_at` to avoid submitting into a redrawing composer. Do not apply
that PTY timing rule as though every managed adapter types terminal bytes.
See [the HTTP API](claudemon-http-api.md#message-and-action-responses).

Claude fires no `Stop` hook for an interrupt, and one that fires while no engine
runs is not heard. For a Claude terminal at work `session/missed_ends.rs` looks
each second at `<config>/sessions/<pid>.json`, where Claude says itself whether
it rests. Only `idle` or `shell` (a shell of its goes on in the background) for a
second and since the last hook of a turn ends one: `busy` also covers subagents
that go on behind the answer, and a word that is not known or a file that cannot
be read ends nothing, nor does a second Claude in the same conversation while the
first is not at rest. Claude before 2.1.172 writes no `statusUpdatedAt`: none of
its ends are found here. How it ended is in the last row of the transcript: an
interruption marker, an API error or an `end_turn`; of a `/compact`, which fires
nothing after `PreCompact` when it fails, in what it prints. Interrupted before a
word was said, both leave no row. It still goes through the hook-owned state path
rather than clearing a managed/federated decision unconditionally.

Without a row Claude puts the prompt (or `/compact `) back into its
composer, and what is pasted next would stand behind it. So `clear_put_back`
(`session/store/composer.rs`) rubs it out with Ctrl-U and Ctrl-K before the queue is typed.
It waits behind the first of those until Claude draws: read all at once, or with a
paste, the keys do nothing. If Claude stands still for 30 s the message goes
without them. It does so only if it is a message that this engine typed: the prompt that Claude's hook
named was exactly that, so no draft stood beside it, and nothing was typed since.
What a person typed is never rubbed out, also not to correct it, but for a bare
`/compact`, of which nothing is lost. In a
terminal whose keys were not all seen (a wrapper's own, one that an engine
before this one ran), or where Ctrl-S may have put a draft aside, which Claude
brings back after any message, it stays and counts as a person's draft.

Where a person's draft may stand in the composer, Ctrl-S goes in front of the
paste, in the same write (`write_message`): Claude puts the draft aside, sends the
message alone and brings the draft back. That holds one draft only, so what the
terminal shows (`look_at_composer`) decides: where "draft stashed" is on the screen
already, no key is pressed, and a new draft beside that one still goes out with the
message. Where the composer is not to be seen whole (a draft taller than the
terminal), the key is pressed unless the person pressed it before. Of several
messages one goes at a time, each once the draft is back (`draft_comes_back`), also
where no end of a turn is heard (a wrapped terminal). Claude does not bring back a
`/…` or `!…` by itself: `bring_draft_back` tries once, after a second. The Enter
that is pressed again when no turn began is not pressed once the draft is back, as
it would send that. Keys that a client types within 100 ms of a message wait
(`held_keys`): Claude takes what it
reads in one go for part of the message. Claude before 2.0.77 or with that key
rebound puts nothing aside: there a draft goes out with the message.

What Claude takes from its terminal is not always what was typed there. A long
paste is given to the model between `<pasted_content id="da83">` marks (go by
those, no size tells), and messages that waited for a turn to end come as one
prompt with nothing between them, each with its own marks. So it is in the hook's
`prompt` and in the transcript. `session/pasted.rs` takes the marks off where
nothing else stands beside them: where text comes in (the hook in `ingest`, the
transcript in `conversation/rows.rs`) and where what older engines saved is read
(`conversation/stored.rs`, `first_prompt` in `store/history.rs`), so what is saved
is not written again. A headless message that is nothing but such a block loses its two
marks when it is shown after a start.

Claude changes more than that: it composes letters, drops colours, puts
`[Image #3]` for a path, and takes some texts for a command or for its own. So
`session/unsent.rs` goes by the count first. If nobody else typed in the terminal
(`composer_is_ours`), the prompt that Claude begins with is the message that is
open, whatever it says; of several it is all, unless it is clearly shorter. That
is on record (`Step::Begun`), and the message is done when the transcript has a
row from then on. Where somebody typed, or after a restart before the hook, the
texts are compared (`run_of`, one item of the chat for one message, so equal ones
are two), first as they are and then by letters and digits alone: messages that
are together exactly the prompt, or else stand whole at its end or its start,
beside a draft or a prompt that Claude put back. In the middle of something else a
message is not known.

`unsent::settle` looks at the chat once, before it puts in anything, and tells in
the order the messages were sent. What the engine puts in is never taken for a word
of the agent's. A session that only History knows gets its provider from there:
without one no chat is opened and the record stays.

## Pending decisions: feed ownership and request ownership

The desktop’s `sessionStore/pendingSlot.ts` selects one feed for a row:

| Row | Feed allowed to park/resolve it |
| --- | --- |
| Any row carrying `hub` | Federation, checked before provider/transport |
| Local Claude PTY (including legacy absent transport) | Hooks |
| Other local managed/stream row | Daemon |

Use `PendingSlot` for mutations and `bornWithPending`/`bornWithEmptyPending` for
construction. A readonly property does not prevent an object literal from
initializing it, which is why construction has its own `SessionWithoutPending`
type. Successful answer acknowledgement clears questions through its explicit
path; it is not a general permission to clear approval cards.

`PendingFencedSession` constrains store-local assignments. Collaborators use
`PendingReadOnlySession`, including readonly question arrays/options; merely
making the outer array property readonly would still allow pushes/splices.
These types are compile-time constraints, not runtime freezing. Snapshot copying
protects normal JSON payloads from caller mutation. `detachToolInput` uses
`structuredClone`, but returns the original object if cloning fails; do not
claim unconditional deep isolation for arbitrary non-JSON objects.

Inside claudemon, feed ownership does not imply only one outstanding request.
`PendingOwner::Primary` represents the hook/driver path and `Ask` the MCP question
shim. `PendingWrite::Park` can displace the other owner’s card; resolving one
owner restores an outstanding displaced card instead of clearing both. The
private pending field forces writes through `write_pending`. Callers use the
state returned by `set_managed_mode`, because their requested mode may not be
the mode left after ownership arbitration. `QuestionGuard` also releases its
owned question if its request is aborted.

## Subagents and background work

Hook `PreToolUse` is deduplicated by tool-use ID across active/completed calls.
Subagent tool calls are excluded from the parent’s work-log cards, but supported
Edit/MultiEdit/Write changes still enter the parent file-change list.

Claude hook bookkeeping uses `live_subagents` and `parent_turn_ended`. A parent
Stop while subagents remain keeps an unblocked session responding; an existing
Approval/Question mode is preserved. The final SubagentStop can return it to
Input. These counters are non-serialized and reset at session/turn boundaries.

Managed provider subagents are keyed by their provider-native child identity.
`apply_subagent_update` applies present optional fields and always applies status;
None means keep the old optional value, not clear it. It re-derives
`background_tasks` from running subagent rows, which can replace a separately
reported wire count. Do not add another counter writer without defining how the
sources combine. `completed_at` is set once on completion and cleared on Running;
these subagent timestamps are epoch milliseconds, unlike `updated_at`’s time type.

`close_stale_subagents` closes remaining running rows when an accepted managed
transition reaches Input. A blocked pending write does not run that reconciliation.
Desktop `closeStaleSubagents` reconciles on SessionStart/UserPromptSubmit. A
subsequent provider update can reopen a row. Providers with no subagent rows do
not have their background shell count re-derived by this cleanup.

The Claude stream driver distinguishes agent work from ambient shell/workflow
activity. Keep its task-kind classification and busy/idle behavior together;
“some background task exists” is not sufficient proof the parent is responding.

## Liveness is not token activity

Only Claude PTY has the heartbeat-like native status-line command that the
renderer stall detector treats as periodic evidence. Managed/stream status lines
are activity-driven; their timestamps can stop advancing while the process is
still alive. `stallDetector` therefore reports alive, silent, or unknown rather
than converting all old status lines into dead sessions.

Managed teardown publishes stopped state. The daemon’s ghost sweep also uses
runtime plumbing and idle thresholds; it does not reap a session merely because
no token update arrived. Do not substitute context occupancy, cumulative usage,
or a progress fingerprint for process liveness.

## Idle shutdown and provider teardown

Hosts that embed the engine (native, `workspacer-rust serve`) stop quiet Claude
stream and Codex sessions (the adapters whose `ProviderAdapter::stops_when_idle`
is true, see `providers/adapter.rs`) after `sessions.idleShutdownMinutes` (default 30, 0
off; read live from hub config on each one-minute sweep through
`EmbeddedClient::set_idle_shutdown_source`). `SessionStore::stop_idle_sessions`
only takes a session at its prompt with no card, compaction, running subagent
or background task, no attached terminal, and nothing the agent scheduled for
itself (`ScheduleWakeup`, `CronCreate`: the timer lives in the CLI's process, so
stopping it would lose the wake). Every session spawned over the API is bound to
an execution engine; only one bound to an engine other than the built-in one is
skipped (`EngineRegistry::pausable`). Test this through
`POST /sessions/spawn-managed`, not by registering a row by hand: skipping every
bound session once kept all of them from pausing with the tests green. Its fence:
every managed submit bumps a per-session activity sequence before looking up
the input channel, and the sweep removes the channel only if that sequence is
unchanged and the row is still idle, under the channel map's write lock. A
racing message either cancels the shutdown or is refused; it is never accepted
into a driver that is then torn down. Mode writes bump the sequence while
holding the row lock, so the fence reads the activity guard and the row in
separate statements (holding both would deadlock).

A provider process that ends by itself leaves `exit_reason` on the row
(`exitReason` from the hub), such as "it was stopped by signal 9". The test is
whether the input channel was still open: every stop from our side closes it
first. A start that failed says `start_failed` instead. While Claude waits to
send a failed API request again, the row carries `api_retry`; the next frame that
shows the API answered clears it.

A live Codex model or effort switch goes with the next `turn/start`, which keeps
it for later turns. `thread/settings/update` needs the experimental API, and
Codex refuses it from a client that did not opt in at `initialize`.

The stopped row carries `stop_reason: "idle"` (cleared by `register_managed` /
`register_spawn`). `session_open` gives it no `ended` mark, so it reads Paused.
Hub `sessions.sendMessage` turns a definite refusal for such a session into a
resume carrying the message (`sessions/service/send.rs::resume_stopped`,
single-flight, claudemon state checked rather than the lagging projection), so
senders that are not native's composer (hub queue, child wakes, jobs) resume it
too. Claudemon still refuses input before a managed driver registers; the
resume uses the spawn's first message rather than changing that.

The reason outlives the row's eviction from memory after seven days (it is in
the history row `GET /sessions/{id}` then answers with), so a session paused
for longer still resumes, for the same senders. An engine restart forgets it:
from then on the session counts as paused by the closing app (below).
`sessions.close` on an idle-stopped session, and a SIGTERM to one, end it: the
reason goes and no message brings it back. A former Lookout conversation is
never resumed by a message, whoever sends it.

The resume is single-flight per session (`send::Resumes`) and waits for
`launch.spawn` as long as the broker allows that launch. `send_budget` adds up
the steps of a send, each with its own timeout, and the Lookout's hold on its
conversation (`handlers::delivery_hold_cap`) is derived from it. A new step or a
longer timeout belongs in those sums. The answer's `redirected` target is the
session the message was handed to, never a second routing lookup.

A session **paused by the closing app** (open, not marked ended, not seen live
this run: `SessionOpen::closed_with_app`) resumes the same way only for the
user's own send with `resumePaused: true`, which native's composer sets. An
agent's or a Peer's message, a wake, a job, the hub queue and a client that does
not ask still get the `ended` refusal, so reopening the app never starts what
the user closed. With `resumePaused`:

- a replaced manager's message resumes (or reaches) its successor, the answer
  naming it (`sessionId`, `redirected: true`); the old one stays stopped, also
  when the successor refuses. Only the replacement journal says a manager was
  replaced; one whose children were merely reparented, with no journal
  operation, still counts as current;
- a former Lookout conversation's goes to the current one (the Lookout route
  runs first), and to none when the Lookout is off;
- images follow the resume as a second step (a launch carries text only), for
  idle-stopped sessions too; without the flag an image send is refused.

Native sends a paused manager's or Lookout conversation's message to the hub
for this reason (`Workspace::hub_resumes`) and resumes every other paused
session itself. A linked machine's manager is resumed by name: its hub takes
ours for a Peer.

A typed refusal (`error` frame `code`) also carries `sessionId`: the session it
was routed to, which may be the successor of the one written to. Native then
names and opens that one.

Native keeps one record per message a resume, or a new session's launch, carried
(`apps/native/src/sessions/resumes.rs`, owned by the controller loop); the
window only holds the draft until the record's outcome (`resumes_settled`).

- The message carries the client's own id (`messageUuid` on `launch.spawn` and
  `sessions.sendMessage`, `first_message_uuid` at the engine), which a stream
  Claude writes to its transcript. The hub's reply repeats it only when the
  engine and provider keep it; without that echo there is no proof either way.
- Read is settled at once, on a `started` or `completed` receipt or the agent at
  work under the message on screen. Nothing else is concluded from what is
  shown: it may be older than the stop.
- Once the hub says the session stopped (it was up since, or the word is from a
  roster read begun `UNCONFIRMED_AFTER`, 60 s, after the resume was taken), or a
  whole roster leaves it out, native reads its conversation once more, with
  `messageUuid`. `message_recorded: false` there is the only proof that it was
  not read. Anything short of it gives the text back saying nothing shows
  whether it was read.
- `resumeRefused`, or the CLI's "No conversation found" error under the message,
  makes it Ended instead.
- `startFailed` (engine `provider_status.start_failed`) settles it as not
  started. The engine says it of a new Claude conversation whose CLI could not
  be run, or exited by itself, with no transcript where it writes one
  (`claude_stream::driver::note_failed_start`): the value is the CLI's last
  stderr line naming an error, else how it exited. The row reads "Couldn't
  start", the composer gets the text back and its hint says why, and the next
  message is an ordinary `launch.spawn` with `resumeSessionId`. The engine
  begins a new conversation under the same id for it (`--session-id`, not
  `--resume`), so the name, folder, ticket and links stay. A launch that must
  rejoin (`require_resume`) is left to the CLI's refusal.
  The mark lives as long as the engine does: after an app restart the session
  counts as used, and a resume of it is refused as having no conversation.

A linked machine's roster read keeps the snapshot events that arrived while it
was on its way (`PeerSeed::overlay`), like the local one, so it cannot roll a
running row back to stopped.

A resume inherits the launch record's model selection (`contextWindow`,
`effort`, `modelIdentity`, `exactModel`, for the same model only) and, when
the caller states no access at all, its permission mode
(`agent_spawn::resume_selection`). Native resumes pass no window, so without
this a 1M-context conversation came back at the default window.

The Claude stream CLI leads its own process group (`provider_group.rs`).
Teardown closes stdin (the CLI flushes its transcript and stops its MCP
servers), waits three seconds, SIGTERMs the group, then always SIGKILLs it
while the unreaped CLI still pins the group id; exit is observed with
`WNOWAIT`. Drop kills the group when a runtime is cancelled. Codex's
`OwnedAppServer` already used the same group discipline. Managed deregister
also clears the PTY-side per-id maps (`term_sizes`, `pending_messages`,
`paste_modes` and the flush bookkeeping) so churn leaves nothing behind.

The daemon `/events` stream emits `session.resync` after broadcast lag. Desktop
and brain consumers reconcile authoritative state on reconnect/resync because a
lost terminal event may never have a later update to repair it. Other clients
must implement that reconciliation explicitly; receiving SSE is not itself a
replay guarantee.

The hub runs one connection's calls side by side, so their order on the wire is
not the order they take effect. `sessions.detachTerminal` followed at once by
`sessions.attachTerminal` could remove the lease just made: the attach answered
`ok`, then nothing streamed. The native app sends no attach while a detach of
that terminal is unanswered (`Shell::detaching`). A refused
`sessions.terminalKeepalive` is the repair for any lost stream. Its `ok:false`
reaches the controller as the error `wire::bus::Refused`, never as an `Ok`
reply, over both the embedded and the network connection.

## Sidebar roster, History and retention

Design and contract: `docs/session-roster.md`.

**Sidebar membership has one rule.** `roster::listed`/`starting` in hub-rs and
its twin `sessionRoster.ts` in desktop main both run the shared vectors in
`contracts/session-roster-cases.json`. A row is listed if it is live, or
*starting* (mode `unknown` on the stream transport or a non-Claude provider,
and not a known shell), or stopped and in the shared `sessionOpen` set or the
desktop layout. There is no time window. Every former `visible()` gate (list,
`sessions.snapshot` publish, queue/PR republish, live streams) uses `listed`. A
stop is therefore always published for a sidebar session, and the hub also
publishes the stop for any session it held live this run. Do not reintroduce a
per-client retention rule: clients render the hub's list.

**`sessionOpen` is the shared sidebar**: `{version, open, ended, cleanup}` in
`<data>/session-open.json`. The hub maintains it from the `sessions.snapshot` stream:

- live/starting adds a session and clears its `ended` mark;
- a stop it saw happen records `ended` before publishing the stop;
- shutdown fences `ended` marks, so a session stopped by quitting reads
  **Paused** (stopped ∧ open ∧ ¬ended); an engine started again before the
  agents it had stopped are gone does not take them back (`agent-shim.md`), or
  their exit would be seen as a stop that happened now, and marked. `ended`
  holds a time and no reason, so a mark an earlier version set that way cannot
  be told from a real end;
- archive (the user's Hide, everywhere) removes the id; unarchive re-adds it.

Nothing leaves the sidebar on its own. The `cleanup` block (threshold
`sessions.cleanupThreshold`, default 20) drives the shared "N ended sessions"
prompt. `sessionOpen.cleanup` is one archive bump, and `sessionArchive.setMany`
undoes it. The one-time migration imports native's legacy `kept_open`.
`sessions.kept` is a compatibility view of open, unended ids.

Desktop main's `sessions.snapshots` deliberately stays live-only: managers read a missing
parent row as a dead parent.

**History is separate from the sidebar, and permanent** unless the user set how
long chats are kept. By itself claudemon only trims bulky old events.
It persists every provider's
sessions through the update recorder. Claude's and Codex's transcripts are copied,
and restored before a resume if the provider deleted the original; every
provider's chat is saved in `chats.db`
([saved chats](../modules/claudemon-chat-store.md)). `GET /history` pages
SQLite, and `sessions.history` exposes it with `hidden`/`onSidebar`
enrichment. `sessions.forget` is the only removal, by the user or for a chat
that is older than the period they set (`daemon/retention.rs`).
Desktop ended rows still
leave the in-memory store after 30 seconds, and claudemon still evicts stopped
rows from memory after seven days. Those are memory bounds, not visibility or
retention rules, because the roster fills evicted sidebar ids from history rows.
Provider transcript retention is a separate concern. See
[SQLite persistence](../modules/claudemon-sqlite-store.md).

The desktop History pane lists daemon rows only
(`apps/native/src/ui/sessions/history.rs`). Conversations started in a terminal
are a list of their own there ("From a terminal", `sessions.outside`), which
leaves out everything that is a session here already.

## Manager lineage and restart recovery

Manager metadata is not a claudemon session-row field. It is nevertheless durable
for eligible launches through `managerReplacementState.ts` and its private
`manager-replacements.json` journal. Recovery restores label, parentSessionId,
isWakeTarget, provider/transport, settings and routing attribution. The Rust hub
no longer runs replacements; at startup it settles any operation an older build
left open (`ReplacementState::settle_abandoned`) so no manager stays fenced. Desktop overlays reject remote rows; the
headless companion uses the shared recovery service.

The journal restores attribution, **not process liveness**. Live tombstone/orphan
maps remain process-local projections. A missing live manager or dangling parent
ID alone is not authority to adopt workers. Use the replacement record and owning
hub, and keep uncertain delivery acknowledgements uncertain rather than blindly
replaying a mutating operation.

`isWakeTarget` is a wire and journal field. Changes must update current producers,
readers and fixtures, including mobile screenshot fixtures. It is unrelated to
OS process-supervisor types or the historical supervisor message prefix.

## Model selection across lifetimes

The canonical selection is an identity plus optional context window, distinct
from runtime-reported capacity and observed occupancy. Legacy `[1m]`/`-1m`
spellings are normalized at ingress and emitted only where provider argv requires
them. Optional `requested_selection`/`resolved_context_window` evidence is
preserved through persistence, transport projections and federation; absence is
not filled from a nearby field that happens to look plausible. The cross-language
contract is `contracts/model-context-windows.json`; see
[usage accounting](usage-accounting.md) for claim precedence and freshness.

## Turn checkpoints

The engine (`services/claudemon/src/session/checkpoints/`, started by
`checkpoints::spawn` in `daemon/mod.rs`) snapshots a session's work tree with
git when each agent turn starts and when it ends, for every provider, so a
turn's file changes can be shown as a diff and put back.

- **Turn boundaries.** One task follows the `SessionStore` update broadcast
  and feeds one worker per session. A turn is the session being in
  `responding`, `approval` or `question`, so approval and question pauses never
  split it. Leaving that set opens a 1.5 s settle window: re-entering it
  continues the same turn (mode flapping), unless a message sent from the
  prompt caused it. The hub's queue sends one as the prompt returns, so
  neither the worker nor a client can count on seeing the session at rest:
  the engine sets `previous_turn_ended_at` then, and both split the turn on a
  change of it. Otherwise the end capture waits until the session's updates have been quiet
  for the window, at most 10 s. A start capture that would begin more than 5 s
  after the turn started is skipped instead. Known limit: the start snapshot
  is taken just after the mode changes, so a write the agent makes in the
  turn's first instant, before the snapshot finishes, counts as before the
  turn.
- **Refs.** `refs/workspacer/checkpoints/<session>/<turn>/{start,end}`, and
  `refs/workspacer/checkpoints/<session>/restore/<ms>` for a restore's safety
  snapshot. Each points at a small wrapper tree: `meta` (a blob, one JSON
  object with the session, turn, phase, times, HEAD, counts and the anchor
  below), `snapshot` (the work tree's tree), `untracked` (a blob, below) and,
  when the metadata names another tree, `restored` (what a restore put back, so
  Undo outlives the turn, or what a turn that pulled is compared with). A tree and not a commit because `git fetch` offers the
  commit of every ref to the server, which knows none of these: 1,000 of them
  cost six round trips instead of one. HEAD is recorded by name only, so an
  amended-away one is not kept alive; only telling pulled code apart reads it. A session id must pass
  `valid_session_ref`
  (`[A-Za-z0-9._-]`, no `..`, git refname rules) to be named in a ref; any
  other session gets no checkpoints. A turn that changed nothing keeps no
  refs, nor does one whose end capture was skipped. A start snapshot and a
  restore's safety snapshot also carry the
  `untracked` record: the paths git ignored then (a wholly ignored folder as
  `dir/`) and the untracked folders that were empty. Neither list is ever
  cut short: when either is longer than `maxFiles` (an in-tree build's
  scattered `*.o`), the record names nothing and says `"overflow":true`,
  and the snapshot is still taken. An overflowed record keeps `rules`
  instead: the bytes of `info/exclude`, of the `core.excludesFile` git
  read (by default `~/.config/git/ignore`), and of every `.gitignore` that
  was itself ignored (outside a wholly ignored folder), so never in a tree.
  Over 1 MiB, or when one cannot be read, it keeps none. Listing reads only
  `meta`; the record is read for the one snapshot a restore targets. A record
  that is there but cannot be read in full (bad
  JSON, a bad hex name, more than 32 MiB) refuses the restore ("cannot
  restore to this snapshot"); it is never taken as empty.
- **Capture** copies the index to a temporary file in the git directory
  (waiting up to 10 × 100 ms while another git process holds `index.lock`,
  then skipping), runs `add -A`/`write-tree` against the copy, and wraps the
  tree (`hash-object`, `mktree`, `update-ref`, the last two started early so
  they cost no extra start-up): the user's index, HEAD, branch and stash are never
  touched. The copy keeps the real index's mtime: git trusts an entry's
  cached stat only when the file is older than the index, so a fresh mtime
  would hide a same-size edit made in the same second as the last index
  write. Every git call is argv only, with every `GIT_*` variable removed
  and hardening `-c` flags (`core.hooksPath=/dev/null`, so no hook runs, not
  even `reference-transaction` on `update-ref`; no fsmonitor, pager, external
  diff, credential helper or signing; `gc.auto=0`). Clean and smudge filters
  (Git LFS) still run. An untracked nested repository with no commit, which
  makes git refuse the whole `add`, is left out (`:(exclude)` pathspec) and
  the add retried; one with a commit is recorded as a gitlink. The end
  snapshot drops (`rm --cached`) every path the start's record had ignored,
  so a turn that edits a `.gitignore` never shows a file that was already
  there as added. After an overflowed start record it drops instead every
  file new since the start that the rules in force at the start cover
  (`Repo::ignored_by`, below), which also hides a file the agent made that
  those rules ignored; if those rules cannot be read it drops nothing. Captures skipped three times in a row are reported as
  `stalled {count, reason}` in the list (native shows a dismissible notice);
  a capture that works clears it. The budget (`maxFiles`, `maxMegabytes`,
  `timeoutSeconds`) is checked from `git status --porcelain=v2 -z` before
  anything is hashed. Capture is skipped, with the reason kept for the list,
  outside a git work tree and during a merge, rebase, cherry-pick or revert. A
  snapshot is written whole or not at all.
- **Reads** run against the session's own cwd (its live row, else its history
  row) and the repository that holds it, a linked worktree included. The diff
  is `diff-tree` between the turn's two snapshots, its patch capped at 1 MiB,
  and it says when HEAD moved during the turn (`headMoved`).
- **Pulled code is left out of a turn.** The end capture compares with the start
  as the pull alone would have left it (`upstream::carry`, below). That tree is
  named by `beforeTree` in the end's `meta` and kept as its `restored` entry.
  `pulledFiles` counts what was left out, `mixedFiles` the files in which
  the two cannot be told apart (counted whole), and `pulledUnknown` says git could
  not tell in half of the time left. A file that ends the turn as it began is
  neither pulled nor changed (`upstream::landed`): `git reset --soft` onto
  upstream, a submodule whose checkout a pull does not move. A turn that only
  pulled keeps no refs, so a later pull of a file it touched can show in
  `outsideChanges`. Work committed in another worktree, pushed, and merged here
  counts as pulled, as it does for a restore. Turns recorded before this compare
  whole folders.
- **Restore** previews by default: which files would be put back, removed or
  recreated, and `outsideChanges`, the files changed again after the turn
  (restoring loses those edits too). The preview returns `previewTree`, a
  confirm token: `git hash-object` of the snapshot it compared and the
  sorted files it would delete. Applying must name it and answers 409 "the
  files changed since the preview, or what restoring would delete did" when
  the work tree no longer snapshots to it or the plan would delete anything
  else (ignore rules unreadable at the preview and readable now, say).
  Applying is also refused (409) while the session works or its end capture
  is settling, and re-checked under the session's capture lock and once more
  just before writing. It first takes a safety snapshot, returned as `undo`,
  then deletes the files the target lacks (removing the folders that leaves
  empty, except ones the target's record had as empty) and writes the rest
  through a temporary index (`read-tree`, `checkout-index -f -z --stdin`).
  Deletions are planned first, so a folder holding only the turn's files
  goes back to the file it was (`x/y.txt` → `x`), a file the turn made goes
  back to the folder it replaced, and a letter-case twin is replaced once it
  is deleted; anything else in the way is skipped with the reason ("a folder
  is in the way", "a file whose name differs only in letter case is in the
  way", "an ignored file is in the way"). A file the target's record had as
  ignored is never deleted ("it was already there, ignored by git, when the
  snapshot was taken"). When the target's record overflowed, every file the
  restore would delete is first checked against the rules in force when the
  target was taken (`Repo::ignored_by`: a scratch repository outside the
  work tree holding the target tree's `.gitignore` blobs, read from a
  streamed `ls-tree`, and the record's `rules`, with a stub git dir and
  `-c core.excludesFile=<scratch>`, so today's `info/exclude` and excludes
  file play no part; then `check-ignore --no-index`). Those it covers are
  kept ("the snapshot's ignore rules cover
  it…"); if the rules cannot be read, no file is deleted ("…could not be
  read to confirm…"). Such a restore removes no folder it empties. Native's Undo previews too: with no
  `outsideChanges` it applies at once, otherwise it shows them and asks; it
  is withdrawn once the agent's next turn starts. Ignored files, submodules, `.git`, paths below a symbolic link
  or a nested repository, and anything outside the work tree are never
  touched; a symbolic link is replaced or removed as a link, never followed. A
  checkpoint taken in another work tree than the session's current one is
  refused. A restore that stops part way answers 422 with its `undo`.
- **Pulled code stays** (`checkpoints/upstream.rs`). A snapshot is of the whole
  work tree, so writing one back after a pull or a rebase would undo upstream's
  commits too. A restore therefore goes to the snapshot with upstream's changes
  since carried onto it (`carry`: a three-way merge per file, from the merge
  base of the checkpoint's HEAD and the newest upstream commits HEAD gained,
  following upstream's renames). Upstream's are the commits a remote-tracking
  branch or `FETCH_HEAD` reaches or HEAD's reflog says a pull brought, less the
  ones the reflog says were made in this work tree since (an agent pushes its
  own); with no reflog, the commit date decides. A pick or rebase copy of an
  upstream commit (same author, date and subject) is upstream's. The agent's
  commits are taken back out of upstream's side, so work that was merged or
  squashed and pulled again still goes. A file that cannot be split (both
  changed the same place, upstream built on the agent's lines or on an edit made
  inside a merge, no merges or time left) stays as it is and is listed in
  `skipped`; `pulledFiles` counts what stays. Ignore rules are asked of the
  snapshot's own tree, never of the carried one. The Undo of a restore follows
  the same rule, and the confirm token covers the tree it goes to. Limits:
  - A commit on no remote is local work, so a local branch merged in is taken
    back; not when merged by its full hash, which the reflog shows the same as
    `git merge FETCH_HEAD`.
  - A file the agent added and pushed, and upstream then renamed, stays under
    its new name and is not listed.
  - A commit made in another worktree, pushed and pulled here is upstream's.
  - `gh pr checkout` of a fork, or a merged remote branch pruned since, leaves
    no sign that its commits came from a remote: they count as local.
  - After switching to a branch that lacks some of the old one's commits, what
    only the old one has still comes back; the preview says so (`switched`).
  - When the checkpoint's HEAD commit was amended away and collected, nothing
    can be told apart and the snapshot goes back whole.
- **Bounds.** After each recorded turn the session keeps its newest
  `maxPerSession` turns and 10 restore snapshots, and unfinished starts are
  dropped. A repository, all its sessions together, keeps 500 turns and
  restore snapshots (`MAX_PER_REPOSITORY`, more if `maxPerSession` is higher),
  none older than 30 days (`MAX_AGE`), oldest dropped first. The newest 10
  turns and the restores of a session in use are never dropped by that; in use
  means live in this engine, or with a checkpoint under 7 days old, since
  another engine's live sessions are unknown here. `Checkpoints::sweep` applies
  it in the background after a turn ends, at most hourly per repository (keyed
  by the common git dir), from any work tree, so a session whose worktree is
  gone is covered. It skips a session whose capture lock is held (an undo) and
  deletes only refs that still point where they did.
- **Old format.** Versions up to 0.171 stored a commit (HEAD as parent, `meta`
  and `untracked` as lines of its message). Everything reads both. The sweep
  rewrites commits more than a day old with a compare-and-swap per ref; one it
  cannot read in full stays. Those versions show a new checkpoint as a turn
  with no counts and refuse to diff or restore it.
- **Two sessions in one work tree.** A snapshot is of the whole work tree,
  so while two sessions work in it at once, each one's turn also holds what
  the other changed during it, and restoring one turn puts back the other's
  files too (the preview lists them). Whose change is whose cannot be told
  from a snapshot, so the turn names the sessions instead: `sharedWith`
  (ids) in the list, kept in the end snapshot's `meta`, and in a preview,
  for every turn it goes back over and everyone at work there since. The
  engine remembers who worked where by session mode (`Spell`), not by
  recorded turns, so a session whose captures are skipped counts; the
  preview also reads the other sessions' refs, for what a restarted engine
  or another one did. A linked worktree inside the checkout is another tree
  (`Repo::discover` decides, not the path). The hub prunes a session it hides (`sessionArchive.set`/`setMany`,
  `sessionOpen.cleanup`) when it is not live; forgetting a session
  (`sessions.forget`) drops all of its refs, also when its worktree is gone:
  they are then looked for in the repositories other sessions ran in.
- **What git does with the refs.** They are outside `refs/heads`,
  `refs/tags` and `refs/remotes`: `git gc` packs them and keeps their objects,
  `git fetch --prune` leaves them, and a plain `git push` of a branch does
  not send them (covered by the engine tests and the hub `git` test
  `a_branch_push_never_publishes_checkpoint_refs`). A manual
  `git push --mirror`, or a configured `refs/*` push refspec, would publish
  them.
- **Routes and bus.** `GET /sessions/:id/checkpoints`,
  `GET /sessions/:id/checkpoints/:turn/diff`,
  `POST /sessions/:id/checkpoints/restore`, and the hub-only
  `POST /sessions/:id/checkpoints/prune`. On the bus, `sessions.checkpoints`
  and `sessions.turnDiff` are passive reads (inert in quiescence) and
  `sessions.restoreCheckpoint` is FULL tier with `sessions.rewindFiles` as its
  authority; it previews unless `preview: false`, which needs the
  preview's `previewTree`. There is no MCP tool; one
  could wrap `sessions.turnDiff` later.
- **Files in the chat.** After a turn, files that no tool call named go into the chat as `file`
  items (`via: "folder"`), which `sessions.changedFiles` reads
  ([the route](claudemon-http-api.md)).
- **Config** `sessions.checkpoints.{enabled, maxPerSession, maxFiles,
  maxMegabytes, timeoutSeconds}` (defaults true, 50, 20000, 100, 5), clamped
  by the hub's `checkpoint_settings` (1–500, 100–1,000,000, 1–10,000, 1–120)
  and read live by the engine at each capture.
- **Native** reads the list when a session is selected and when its turn
  ends, then every 2 s while the answer says `working` and the session is at
  rest: the last turn is stored 1.5 to 10 s after it ends, and a window that
  opened the chat in between never saw it end (`MAX_REREADS` stops it). Each recorded turn carries `anchorAt`, the timestamp of
  its last conversation item, on the transcript's own clock; native places the
  card "N files changed +a −d" under the last transcript turn
  that started at or before it, and only falls back to the engine's start time
  (with 2 s of slack) when there is no anchor. A transcript without
  timestamps shows no recorded cards, only the tools' estimate in the same
  card (`ui/sessions/changes_card.rs`). The card opens the files, each with
  its own diff (`diff::rows_by_file` splits the patch); "Restore
  files to before this turn" (preview, warning, confirm, Undo) is offered
  for every provider. "Rewind files to here" on a Claude message opens the
  same restore under the message when a recorded turn began there
  (`turn_of_message`). Without one it is Claude's own `rewind_files`, with a
  warning: that knows only the edits Claude's tools made, so it drops a later
  hand edit to those files, leaves what shell commands changed, has no undo,
  and still reports success.

## Verification

Relevant suites cover daemon state/store ownership, pending-slot boundaries,
renderer history grouping and stall signals. Use existing generation/restart and
pending-owner regression tests when changing these paths, plus the API tests for
queue/response behavior. Model/context changes additionally require the shared
contract loaders, and manager recovery changes require the companion integration
suite. Unit coverage does not prove every live external provider version behaves
identically.

### The hub's rows lag the engine

`Sessions::rows` follows the engine's updates (`refresh`), so under load a row
can be missing or old while `sessions.snapshot` already answers from the engine.
A check that refuses an unknown session asks the engine too (`known`). The
message queue reads the engine's row right before it sends (`row_now`) and
ignores rows older than the send when it counts turn ends. A snapshot is built
and published under `publishing`, or one built before a change would go out
after it. To test for this, delay `refresh` before and after its read.

### An ended row may only be paused

A session stopped to save memory (`sessions.idleShutdownMinutes`) has an ended
row and resumes when it is next messaged. Ask `Row::over()` when deciding
whether anyone is still there: hidden from `list_agents`, dropped as the target
of a wake, a progress update or a watch. `Row::ended()` only says that no
process runs.

## A paused assistant is open, but no process runs

The idle shutdown stops the assistant's Session too. `lookout.open` then
answers `started: false` and starts nothing, because its next message wakes it.
So a client must not wait for a live row after `lookout.open`: a Paused one
opens as it is (native `sync_lookout`). Its folder (`agents.lookout` or
`~/.workspacer/lookout`) is no project and no repository: do not offer it as a
default project, and do not warn there about skipped turn checkpoints.

## The hub's row lags the engine

`sessions.snapshot` answers from the hub's projection, which follows the
engine's updates a moment later. Whoever answers a call that changed a Session
must bring its row up to date first (`Sessions::catch_up`, used when a message
resumes one), or a client that reads it straight after finds the old state.
Ask the engine, not the projection, when a decision depends on it
(`Sessions::waiting_stopped`).

## How a turn ended is the engine's to say

A `working → idle` change says a turn is over, not that it went well. The
engine records how (`session/state/turn.rs`): a stop the user asked for wins
over the process going away, that over a reported error, that over a
refused permission, and that over finished. `last_turn` is absent while a turn runs and reaches SQLite as
`interrupted` meanwhile, so a crash or a kill leaves the truth behind. Read the
kernel's `TurnEnd` for any new "it finished" (alerts, push, waits, the queue)
rather than the mode change.

- Claude ends an interrupted turn with `terminal_reason: aborted_streaming`,
  or `aborted_tools` when a tool was running, both with `is_error: true`.
- Claude says `system/permission_denied` for a call it refuses without asking
  (Auto mode's safety check, a deny rule), then goes on with the turn, whose
  `result` reads as a success. The turn is `blocked` until a call the agent
  made after seeing the refusal works (`claude_stream/translate.rs`,
  `Refusals`): one made in the same API message can still arrive and succeed
  after it, and proves nothing. When Auto mode could not check a call at all,
  that `result` carries `is_error: true` with the agent's own closing words:
  no error. A terminal (PTY) Claude's refusals are not read; it has a
  `PermissionDenied` hook for them.
- Codex at a sandboxed access level follows the same rule (`codex/refusals.rs`).
  At `ask` and full access its refusals stay ordinary failures.
- A PTY Claude's failed turn fires the `StopFailure` hook and never `Stop`.
- A usage window past its `resets_at` is empty whatever its last percentage
  says: nothing reads an idle Session's account again (kernel `usage`).
- The message queue's hold is derived from `lastTurn`, never stored; only its
  release (`released`) and "continue at the reset" (`atReset`) are.

## When a session surfaces

`surfaced_at` / `surfacedAt` (epoch ms) is when something last happened on a
Session that somebody follows: a message reached the agent, a turn began or
ended, or a card opened (the next in a queue is one too; the same card said
again is not). `SessionState::note_rest` and `note_message` are the only live
writers. Order a list by this and not by `updated_at`, which moves with every
bit of output and makes working rows swap places. The `sessions.surfaced_at`
column keeps it across a restart.

- Anything that reads a session's past through the live paths must say so, or
  every row jumps to the top after a restart: a reattach holds a
  `SessionStore::replaying` answer, and a tailer that reads its file from the
  start holds `SessionStore::reading_back`, which dates what it reads by each
  entry's own timestamp.
- `SessionStart` with `source: "compact"` arrives in the middle of a turn that
  goes on: `apply` leaves the mode alone unless the compaction was asked for
  (`PreCompact`'s `trigger: "manual"`).

## Silent and deaf agents

`session/store/silence.rs` keeps when each session last gave a sign of life:
anything it streams, a hook, PTY bytes, or a message sent to it. A sweep every
10 s puts `quiet_since` on a session mid-turn that gave none for 5 minutes and
runs no tool. An interrupt still unanswered after 10 s puts
`interrupt_unanswered` there. Neither ends anything: the user does, with
`sessions.endAndResume` (SIGKILL, then a resume on the same conversation, the
queue staying held).

- `note_sign` looks the session up, so never call it with a `states` entry
  held: the map locks itself and the thread waits for itself. With one held,
  use `restart_silence`.
- `sessions.approveSame` compares tool, input (less Claude's `description`)
  and project again on the hub before it allows the requests a client named.

## Unsent text on disk (native)

`apps/native/src/sessions/kept_drafts.rs` keeps composer drafts, half-typed
answers and the New session message in one 0600 file per hub
(`native-drafts/<sha of scope>.json`). `Workspace::unsent` builds the whole set
from the live inputs, so a draft that was sent, or a deleted session's, is gone
because it is no longer in the set; no send path has to clear the file. A
blocking question card is keyed by its words, not its id, because a card asked
again after a restart has another id. Secret answers are never in the set.
