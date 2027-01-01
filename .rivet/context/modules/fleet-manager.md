---
title: "Fleet Manager: the delegating manager agent, its wake loop, succession and briefs"
tags: [fleet-manager, wake, supervisor-nudge, worker, parent, briefs, mcp-facade, succession, wire-format, codex, header, block]
related_paths:
  - "services/hub-rs/src/services/fleet/wakes.rs"
  - "services/hub-rs/src/services/fleet/fleet_messages.rs"
  - "services/hub-rs/src/services/fleet/progress.rs"
  - "services/hub-rs/src/services/fleet/thresholds.rs"
  - "services/hub-rs/src/services/fleet/manager_replacements.rs"
  - "services/hub-rs/src/services/launch/launch_instructions.rs"
  - "services/hub-rs/assets/manager-doctrine.md"
  - "services/hub/cmd/brain/handlers.go"
  - "services/hub/cmd/hub/mobile.html"
owner: Damien Touchette
last_reviewed: 2026-09-26
---

# Fleet Manager: launch, wakes, ownership, and memory

> The Electron app has been deleted. TypeScript file names below (for example
> `supervisorNudge.ts`) describe how its implementation worked; the live owners
> are the Rust hub's fleet services listed in `related_paths`, and the manager
> doctrine is `services/hub-rs/assets/manager-doctrine.md`.

## Names and scope

Fleet Manager is the product role. `isWakeTarget` is the current session/journal
flag; the rename from `isSupervisor` has already happened. Files named
`supervisorNudge`, `SupervisorSection`, or `ensureSupervisorHome` still implement
active manager features. Do not delete them because of that legacy name.
The Go process-supervisor packages are a separate concern.

`supervisorNudge.ts` routes child finishes, blocks and catch-up messages. It also
supports ordinary agents receiving their own children’s wakes; being a parent
is not the same as being a fleet-wide manager. Role changes must preserve this
distinction and the persisted/wire spelling of `isWakeTarget`.

`main/shared/managerDoctrine.ts` is the shared manager instruction source;
`renderer/lib/fleetManager.ts` re-exports kickoff construction. Doctrine tells the
manager to delegate substantial work, obey explicit user/workflow choices, and
rely on host wakes after dispatch rather than polling. It is not additional
permission to merge, publish, or perform work outside the user’s authorization.

## Launch and requested configuration

Renderer manager launch reuses an appropriate live manager or creates/resumes
one through the host launchers. `manager: true` produces manager role metadata.
The native/bus launch bodies also resolve this role so entry points do not rely
on a renderer remembering to supply every setting.

- Provider resolution prefers an explicit supported provider, then
  `agents.managerProvider`, then the configured fallback logic in
  `main/lib/roleProviders.ts` (Claude when no recognized setting exists).
- `main/lib/roleModels.ts` resolves per-provider `agents.managerModels`,
  `managerEfforts`, and `managerContextWindows`. Preserve null-versus-absent
  context preferences and resume behavior; do not apply a different harness’s
  model string as a generic default.
- `deriveFleetRoot` uses an explicit fleet root, otherwise project/common-parent
  logic and the home fallback. `ensureSupervisorHome` names Workspacer’s home;
  it does not resurrect a separate supervisor role.
- The manager’s own model preferences are distinct from the routing matrix used
  for worker selection. Report requested config separately from live telemetry.

Supported launches use the ordinary ambient facade tool surface; manager metadata
controls role/wake behavior, not a wider per-session tool grant. Native permission
modes are provider configuration. Pi is rejected by normal Workspacer spawning.
The Windows Codex PTY hybrid has its own facade-ready/token-injection path and
must not be described as an intentionally tool-less manager.

Managers receive standup/checkpoint/handoff (plus response cards) as the
`workspacer-fleet` plugin for their session only: Claude via `--plugin-dir`,
Codex via its app-server's `skills/extraRoots/set`, both from the bundle in
`~/.workspacer/agent-skills/<version>/` (see the agent-spawn domain doc).
`installManagerSkills` now serves only harnesses with no per-session channel
(Copilot's `~/.copilot/skills`) and refuses Claude/Codex, whose personal copies
would leak into every later session. Strict mode (manager replacement) throws
instead of degrading, on both paths. Ordinary agents get the separate
`workspacer` plugin, so neither role discovers the other's skills.

## Finish wakes

The desktop watches working→idle transitions through `nudgeParentOnFinish`.
A child with a live local parent can report to that parent even when the parent
is an ordinary agent. The manager-replacement journal can retain completion
information independently of immediate delivery.

`onFinished` ignores boot-idle sessions with no received user task and coalesces
by parent over 1.5 seconds. Delivery rechecks the live worker: a worker that
resumed working or produced a different reply during asynchronous evidence
capture must not report an obsolete finish. It derives stopped/failure state,
validates structured result or terminal escalation and records the result in
dispatch history. (Review evidence capture went with the Electron review board;
the wake grammar still renders a `reviewEvidenceId` an entry carries.)

Completion and escalation batches are separate. A valid escalation is not a
successful result, and malformed/missing result data does not waive the requested
contract. Deduplication includes the meaningful finish signature, which names the
message the turn answered (`wakes.rs::final_turn`): the same words answering a new
message are a new finish, unchanged repeated idle observations are not. A worker
that ends while it is blocked has no working→idle edge, so `observe` takes
blocked→ended as its finish.

Delivery follows current worker ownership through the replacement journal.
A message may be held durably during handoff. Otherwise every Fleet message
(wakes, watches, progress notes, a paired worker's results) goes through
`fleet/delivery.rs::FleetDelivery`, which calls the session service's own send
(`send_from_hub`, attached through `sessions::fleet_hooks::HubSend`). That send
resumes a recipient the idle shutdown paused, as a user's message does, and
refuses one the user or the closing app stopped. Never post to
`/sessions/{id}/message` directly: the engine refuses a paused session, and the
wake is lost. The send answers delivered, refused or uncertain. Delivered books
the finish signature; refused is retried (5 s doubling to 5 min, about 40 min in
all: `delivery::retry_after`); uncertain is never repeated.

A paused session's row says `ended()` but not `over()` (`SessionRow`). Use
`over()` when asking whether a parent can still be told or a child was stopped.
Only a direct parent is brought back: the fleet-wide "blocked" broadcast skips
paused managers. A successful acknowledgement proves acceptance for delivery,
not that the parent completed the requested follow-up. Ordinary parents get
ordinary-parent wording; managers also receive workflow guidance.

The desktop’s two-minute backstop scans idle live parents with children whose
unreported finish is older than three minutes and newer than the parent’s last
activity. This now includes ordinary parents, not only `isWakeTarget` rows.
It remains a recovery mechanism, not a guarantee that a missing/ended parent can
receive a message.

## Blocks, progress, and threshold watches

Blocks debounce for 20 seconds; clearing the block cancels the pending timer.
Recipients include live managers and the child’s live direct parent, excluding
self. Coalescing and replacement-aware routing avoid duplicate or misaddressed
wakes, and parked successors are not prematurely awakened.

`report_progress` derives the caller from its session credential and the recipient
from current parentage; the caller cannot nominate an arbitrary manager. The
desktop implementation flattens a note to one line, limits it to 500 string code
units, requires at least one minute between reports, and caps a worker at 20.
Refusals are explicit. The budget is charged before the send, so two reports at
once cannot both pass, and given back when the send fails, except when the
outcome is unknown (`UncertainDelivery`): the note may have arrived. Check the Go twin when changing these bounds or recipient
rules; semantic progress is not a substitute for host-observed completion.

`notify_when` is a separate one-shot watch service. Watches and undelivered
reports are saved in `fleet-watches.json` and survive a restart; a watcher or a
watched session this hub has no row for (yet) is kept, not dropped, until it is
closed or two weeks pass. A fresh Lookout conversation takes over the old one's
watches (`Thresholds::move_watcher`). A session with children at work, or a
child's wake on its way, has not `finished` (`Wakes::children_running`).
Through the MCP facade it wakes the caller unless `notifySessionId`
names another session; on the bus the default is still the target's parent. `on`
watches moments (`finished`, `blocked`, `ended`) and is how the Lookout hears about
sessions it did not start (those it did report by themselves, below). Only a finish
after arming counts; the sweep runs every 3 seconds while such a watch exists and
also reads `user_prompts`, because a short turn can fall between two reads. A
watch whose session ends reports that, unless its watcher is the parent, which
gets the finish wake anyway. Cumulative token,
cost and idle predicates are distinct from `contextUsedPct`. The latter requires
fresh, consistent runtime context-health evidence, compatible provider identity
and a valid decimal epoch; requested/catalog capacity does not authorize an
automatic context wake. The two-minute health-age gate and future-time checks
are tested across the desktop and headless implementations.

Headless predicate accessors prefer the current raw snake-case status block where
high-frequency updates may precede the compatibility overlay. Keep raw and camel
projection types aligned and test raw-only updates. A predicate added only to the
desktop service silently leaves headless managers with different behavior.

## What the Lookout starts reports to it, without a parent

A session the Lookout starts has no `parentSessionId`. `SpawnCoordinator` puts
`reportsToLookout` on its launch record instead (never taken from the wire, kept
by a resume, moved by a provider switch). `lookout::reports::parent(row)` turns
that into the stand-in parent `@lookout`, so `Wakes` and `Progress` run their
ordinary paths for it, with three differences: a finish is held while the
session has children at work; what a parent would be sent goes to `Reports`
(`lookout-reports.json`), which delivers it when the Lookout is idle; and the
user closing the session mid-work is told too. Read a session's parent in those
two services through `reports::parent`, not `parentSessionId`, or the Lookout's
agents silently stop reporting. One it starts on a linked machine has no row
here: its reports come through the dispatch (see hub-federation, "A dispatched
worker reports back"), and its entries carry `hub`.

## What a parent is owed survives a restart

`fleet/child_finishes.rs` keeps, per child, that it was working and whether its
finish was told; `Wakes` saves it to `child-finishes.json` from its run tick and
at close. `begin_close` fences the shutdown first, or every session the app stops
would be recorded as finished. After a start (`Wakes::prime`) a child that was
working and is not running is `interrupted`; one that is idle finished meanwhile.
The engine may still list an interrupted child as ended, so never read "no row"
as the only sign of it. A parent that is not running is owed until it runs again;
nothing here starts it, and no agent's message can (`resume_stopped`). The user's
own message to such a parent starts with `Wakes::children_note`, a hub block
(`workspacer_kernel::hub_blocks`), so every client shows only what the user
typed. It goes on both ways such a message arrives: `sessions.sendMessage`
(`deliver_send`) and `launch.spawn` with `resumeSessionId` (the desktop app
resumes a paused session that way), in `SpawnCoordinator::note_children`.

Why a turn failed (`wakes::failure_reason`) is the row's `lastTurn`; the reply's
`⚠️ Error:` line only speaks for a row without one.

How a session ended (`child_finishes::ending`): `stopped by the user` when
`sessions.signal` came from a client that is neither the hub nor an agent's
credential, `its process ended: …` when the engine row has an `exitReason` (or, for a CLI
that never got going, `startFailed`),
`stopped/killed` when an agent stopped it or nobody knows.

## Wake text is a stored wire format

`main/shared/fleetMessages.ts` builds and parses worker-finished,
worker-escalated, catch-up, blocked, threshold, and progress messages. The legacy
`[supervisor]` blocked header is still parsed from stored transcripts. The desktop
and web renderer share the parser; mobile HTML has a port that must stay aligned.

Keep the builder, parser, mobile handling and round-trip fixtures together.
All-failed and still-running wording has distinct meaning. Structured extras are
joined by session ID; arbitrary full-reply prose must not be scanned as a forged
result block. A size-capped serialized result may not be valid JSON, so renderers
must preserve parse/missing-result caveats.

## Manager lineage and restart recovery

The private `manager-replacements.json` journal is durable authority for manager
lineage (launch metadata, worker parents, owner redirects, wake signatures).
Starting a replacement was an Electron board feature and is gone with it: the
Rust hub has no `ReplacementService` and no bus method that starts, binds or
resolves a handoff. Because only that board could finish one, startup
(`ReplacementState::settle_abandoned`, called from `fleet::install` once the
task store is open) settles every operation an older build left open: where
task ownership moved, or an interrupted transfer can still be completed, the
successor owns the fleet; otherwise the handoff is cancelled and the source
keeps it. Nothing is replayed; held messages stay in the journal. A transfer
the task store refuses stays fenced and is retried next start.

A host-owned handoff takes precedence over legacy standalone handoff files:
ownership has already been transferred by the host protocol, so the successor
must not repeat adoption, terminate/reopen the predecessor, or consume/delete an
unrelated shared handoff file. The facade’s ordinary `spawn_agent` does not let a
manager create its own replacement role.

Standalone recovery still uses the intended predecessor from a handoff file or
confirmed orphan evidence. `sessions.orphans` reports candidates; it does not choose
one. A bare dangling parent ID is not proof that the parent was the intended
manager. Live tombstones are bounded projections, retained while associated
children exist, not a substitute for the durable journal.

`reparentChildren` handles live rows and pending spawn metadata, refuses invalid
successors/self-parenting, and excludes federated rows. Task ownership is persisted
before mutating in-memory parentage; pending wakes follow the new owner. Do not
reduce this to changing a `parentSessionId` string or claim no lineage is recorded.
A timeout/interrupted acknowledgement leaves an uncertain outcome that recovery
must reconcile; it is not permission to repeat a mutation blindly.

## Briefs and project memory

Project `.workspacer/brief.md` files record Now, Direction and Recently; the
manager’s fleet brief also carries user preferences and cross-project state.
The shared doctrine directs first-turn reading of its own fleet brief, then
project context relevant to the request, not an unconditional scan/write of every
project. A brief is durable task memory, not a runtime liveness database.
A linked worktree's brief is its main checkout's (`briefs/mod.rs::brief_home`),
unless Git tracks the worktree's own copy.

`briefs.append` is an inspect-then-edit addition under an advisory lock with
outside-write checks; overlong lines are refused rather than truncated.
`briefs.check` is a read-only reconciliation report. `briefs.archive` moves old
Recently entries into the archive rather than silently deleting their history.
When result/session fields are supplied, preserve the host’s factual contribution
and keep the manager’s own text to significance rather than duplicating evidence.

A user-edited Workspacer home README is preserved; automatic migration is limited
to the recognized legacy/empty form. Manager skills, briefs, runtime metadata and
replacement journals have different lifecycles—do not treat any one as the whole
manager’s memory.

## Verification

Exercise ordinary-parent and manager wake paths, failed/held/accepted deliveries,
coalescing, restart ownership, structured result/escalation round trips, and both
threshold implementations. Manager launch changes require provider/model/context
preference tests and facade injection tests, including Windows hybrid argv.
Replacement changes require the shared service tests and real companion protocol
suite. See [agent spawning](../domains/agent-spawn.md),
[session lifecycle](../domains/session-lifecycle.md),
[facade](mcp-tool-facade.md), and [headless services](headless-desktop-services.md).
