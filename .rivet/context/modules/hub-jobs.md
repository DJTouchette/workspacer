---
title: "Hub Jobs: recurring/one-off tasks (spawn an agent, call a capability, run shell)"
tags: [hub, rust, jobs, scheduler, automation, security-invariant, desktop]
related_paths:
  - "services/hub-rs/src/services/scheduling/jobs.rs"
  - "services/hub-rs/src/services/scheduling/jobs/events.rs"
  - "services/hub-rs/src/services/workspace/worktrees/reuse.rs"
  - "services/hub-rs/src/services/scheduling/jobs/reference_tests.rs"
  - "services/hub-rs/src/services/scheduling/jobs/docs_tests.rs"
  - "services/hub-rs/src/cli/admin.rs"
  - "services/hub-rs/src/mcp.rs"
  - "services/hub-rs/tests/jobs.rs"
  - "landing/docs.html"
owner: Damien Touchette
last_reviewed: 2026-09-30
---

# Hub Jobs: scheduled agent, capability, and shell actions

## Current Rust ownership

The current scheduler/spec/history/execution owner is
`services/hub-rs/src/services/scheduling/jobs.rs` and its submodules. CLI jobs use
`src/cli/admin.rs`; MCP is in `src/mcp.rs`. Run the Rust `--test all jobs::` tests
and the owning library tests. `services/hub-rs/JOBS_MIGRATION.md` records intentional differences
and real restart/failure evidence. The policy descriptions below are retained;
Go files, helper names and Go test/harness commands are historical reference
only, not a dependency of scheduled work or current validation.

Historical execution, when deliberately requested, uses the separate pinned
checkout described in [scripts/reference/README.md](../../../scripts/reference/README.md).
This crosswalk does not certify platform or release gates.

## Queued jobs (`host`, `priority`)

A spawn or shell job with a top-level `host` (`local`, a federation peer name
or `any`) no longer runs inline: context steps run here, the prompt is
rendered, and one work-queue item is submitted through the same routing as
`queue.submit` (history `queued <itemId> on <host>`). While that job's
previous item is queued or running (or its peer cannot be asked) the next
fire is `skipped`. `priority` orders the item. `call` actions refuse `host`.
Approving a `replaces` proposal carries both fields. Details and invariants:
[hub-work-queue](hub-work-queue.md).

## A worktree of its own (`spawn.worktree`)

A spawn with `worktree: true` launches with `worktree`, `requireWorktree` and
`reuseWorktree` (queued: `spawn.worktree` on the item; the machine that starts
it adds the other two from `source.jobId`). Without a worktree the run fails: it
never falls back to the user's checkout.

`Worktrees::create_for_job` (`workspace/worktrees/reuse.rs`) takes one of the
same job's earlier worktrees again. The allocation record in the worktree's git
directory carries `job`; only such a worktree is looked at. It is moved, under
the maintenance lease, only when no session is in it (idle is in it; the sidebar
session of a finished run counts until it ends or idles out), `git status` with
every untracked file is empty, no index entry is hidden, no operation is
unfinished, it is not locked, has no submodules, and every commit of `HEAD` is
on a remote-tracking ref or in the new start. In doubt it stays as it is and the
run gets a new one. A branch that was ever committed to or pushed is left where
it is (it may be a pull request's) and the run gets a new branch. Ignored files
stay. Nothing is deleted.

The sessions that were in it go into the record's `earlierSessions`. Resuming
one of them there is refused, and so is a fork or a handoff of one
(`reuse::taken_over`, asked by `launch_owned` while it holds the worktree's
admission): a Paused session keeps its folder, and would
otherwise commit onto the later run's branch, possibly beside its agent. The
`dev` in the record is not compared, since btrfs and macOS can number a disk
anew at each boot. Only providers with `stops_when_idle` (Claude stream, Codex)
free a worktree by themselves; for the rest somebody has to end the session. A
squash-merged branch whose remote-tracking ref was pruned reads as unpushed, so
its worktree is kept.

## Event triggers (`trigger.kind: "event"`)

`scheduling/jobs/events.rs` asks `workspace::pull_requests` (`search`, and
`inbox::mine` for checks) and `workspace::tickets::mine` every 2 minutes, and
`sessions.snapshots` every 30 seconds, only while an enabled job wants it. It is
not an adapter of the link watch: that one follows what a session is *linked*
to, and a new pull request has no session. `jobs-events.json` holds, per job,
since when it watches, what it has seen, what waits and its starts of the day.
Pausing a job drops all of that, so resuming never replays.

- **Loops.** `Service::whose`/`origin` say which job made a pull request or a
  session: the row's `jobId`, through `parentSessionId` and `continuesFrom`; for
  a pull request the sessions linked to it as author that began before it was
  opened, else the job whose worktree is on its branch. `may_start` refuses the
  job itself and every job with an event trigger when the maker has one too (or
  is deleted), so a chain is one step long. A `branch` link of a session that is
  no job's proves nothing (it only sits in the same folder). One opened during a
  run and not known to be somebody's is held for 6 minutes; if it is the user's
  own it is then skipped, visibly. A ticket has no link at all, so one filed
  while any event job worked is skipped, visibly. Checks are also limited to one start until they pass again.
- **Bursts.** One run a job, 3 at work over all event jobs, 5 an hour, 20 a day,
  20 waiting. All of it is decided in `due_events`, under the scheduler's lock.
- **Untrusted text.** `Happening::new` is the only way text gets in: every part
  goes through `link_updates::quote`. It is appended after `fill_prompt`, so an
  `{{output}}` in it stays as it is. The launch says `skipPermissions: false`:
  neither `agents.jobFullAccess` nor `claude.skipPermissionsDefault` applies,
  and `access` reports the same to the Jobs page. It also says
  `toolsAsk: true`: Claude is not given `mcp__workspacer` as a whole but only
  `UNASKED_TOOLS` (not all that are marked read-only: `read_file` opens any
  path), Codex asks by itself,
  and other providers get no facade. Without it an agent in `default` mode could
  call `spawn_agent` with `skipPermissions` unasked. It is in the launch record,
  and resumes, forks, provider switches, handoffs and respawns keep it.
- A tracker's (or the checks') first good read is the baseline, not news, so one
  that was signed out does not flood. A hub before this feature drops an
  `event` row from `jobs.json` at its next save.

## Ownership and entry points

The hub owns job validation, storage, scheduling, execution, and history in
`services/hub/internal/jobs`. Jobs execute while that hub is running. An
independent `workspacer serve` host can continue after a desktop client closes;
an app-owned hub is part of the desktop's supervised process tree. Closing the
owner does not leave an independent scheduler behind.

The desktop Settings → Jobs editor, web backend, MCP facade, and
`workspacer jobs` CLI call the hub's six methods: `jobs.list`, `jobs.upsert`,
`jobs.propose`, `jobs.remove`, `jobs.run`, and `jobs.history`.

All six registrations in `services/hub/cmd/hub/main.go` use `jobsTrusted`,
which requires **AuthenticatedHost AND Trusted AND scope operator**. That is
the historical Go hub; in Rust the same check is `Service::owner`
(`services/scheduling/jobs.rs`), with one exception. The user's own device
paired with Full control (`Service::watcher`: its record in the scoped token
store, read at each call, `Record::is_full_control_device`) may call
`jobs.list`, `jobs.history` and `jobs.run`, and `jobs.upsert` only to change
`enabled` of a job that is not a proposal (`Service::switch`). Approving,
editing, creating, proposing and removing stay the owner's. A session's token
is operator scope too, so scope alone still says nothing: it is refused, as are
plugin, view, triage, peer and provider credentials. The error is “requires the
server owner.” Do not infer access from a tool appearing in an MCP catalog.
`services/hub/cmd/hub/peersconfig_test.go` pins owner-versus-scoped-operator
administration; the registration code also gates `jobs.propose`.

The facade exposes `list_jobs`, `job_history`, `propose_job`, `run_job`, and
`remove_job` in its operator surface, but no upsert/enable tool. Facade calls
use its own bus connection; that connection must satisfy the hub's owner
check. The MCP client's catalog scope and the facade's bus credential are
separate checks. The CLI reads `HUB_TOKEN` or the persisted host token unless
`--token` is supplied; a supplied scoped token does not acquire owner rights.

## Spec and execution

A job has a name, enabled flag, trigger, and action. `Validate` is the
spec authority; the UI is an editor over that contract.

| Trigger | Scheduling |
| --- | --- |
| `interval` | `everyMinutes >= 1`; reanchors from now after a due tick; a restart keeps the remaining wait |
| `daily` | `at` in HH:MM, hub-local time; `days` is 0–6 (Sunday–Saturday), empty means daily |
| `once` | `once` is RFC3339; disables at fire time even if execution fails |
| `event` | `event` names what it waits for; see “Event triggers” |
| `manual` | Runs through `jobs.run`, without a scheduled next time |

Actions are `spawn` (cwd and prompt required), `call` (method required), or
`shell` (command required). Call actions and context calls reject `jobs.*`
recursion and `hub:` federation. A shell command remains ordinary host code;
these method restrictions do not sandbox it.

Spawn first runs its context steps, then calls `launch.spawn` with cwd, job
name as label, and any provider/model/effort/permissionMode fields. It then
calls `sessions.sendMessage` with the returned session ID and prepared prompt.
Calls use the hub's self-dialed bus client, so the selected provider's current
spawn validation and routing apply. The job schema has no profile ID or MCP
item selection; do not describe historical profile scrubbing as a separate
job authority boundary.

A run has one 15-minute context budget shared by context steps and action
calls. Shell commands use `/bin/sh -c`, or `cmd /C` on Windows.

A spawn run lasts as long as its agent works (`jobs/follow.rs`). After the
launch the job stays in `running`, with a `following` entry in
`jobs-state.json`, and the scheduler reads `sessions.snapshot` every 3 seconds.
What it relies on:

- The run ends by the row's `lastTurn` (`TurnEnd`), at least 4 seconds old and
  not older than the run, and only while no agents still do its work: a queued
  message or a worker's report starts the next turn. A limit with `continuesAt`
  is still working.
- A session that ended and was replaced (`continuesFrom`) hands the run on.
- A session nobody lists is given 2 minutes, a linked machine 24 hours: after a
  hub restart rows arrive late.
- With `host` it follows the queue item until that names the session. The queue
  lets go of an item at the first approval; the run does not.
- A hub that stopped between launch and answer finds the session by `jobId` and
  start time. Every other left-over run is recorded as interrupted.
- A followed run is not a running job to `fleet.quiescence`; its session is.

A due invocation encountered while that job is still running records
`skipped`, never queues. Sleeping through multiple interval ticks produces
one due run on wake, then reschedules from now. Run history keeps the latest
30 records per job with status `ok`, `error`, or `skipped`, and the session as
`sessionId`; `jobs.list` also exposes `running`, `nextRunAt`, `lastRun`, and
`run`, the open one (`running` or `waiting`). These live fields must be left out
of what `jobs.upsert` sends back. Failed runs publish `notifications.posted`.
`jobs.changed` (empty payload) follows every write, run start and run end; the
native client re-reads `jobs.list` on it, and the runs once a page showed them.

## Context steps and guards

At most four steps run before spawning. Each is a shell command or bus call.
A shell step uses its own optional cwd; it does not inherit the spawn cwd.
Output is trimmed before guards run:

- `skipIfEmpty` treats empty text, `{}`, `[]`, `null`, and `""` as empty.
- `skipUnlessMatch` uses a Go regexp, compiled during validation and checked
  against the full trimmed output before elision.
- `ignoreExitCode` tolerates an `exec.ExitError` from a shell step. It does not
  apply to bus-call failures or failure to start a command. In the current
  runner, a context-killed process can also return `exec.ExitError`; this flag
  must not be documented as a guarantee that every timeout remains an error.

A veto prevents spawning, records `skipped`, and sends no failure notification.
Each accepted output keeps up to 12,000 bytes from its two ends, plus an elision
marker. These are byte slices, not Unicode character limits. Run-detail and
shell-tail caps likewise count bytes.

`{{output.N}}` selects the Nth step (1-based); `{{output}}` selects the last.
If no recognized placeholder is present, all outputs are appended as fenced
blocks. If any recognized placeholder is used, unused outputs are not appended.

## Hand editing and storage

The default files are `<user-config-dir>/workspacer-hub/jobs.json` and
`jobs-history.json`, written atomically with mode 0600 on systems supporting
POSIX permissions. The `--jobs-file` hub flag selects the spec location;
empty disables job registration and scheduling. Shell jobs run with the hub's
OS permissions and environment. Editing the spec is equivalent to editing a
crontab: it installs unattended host code.

`reloadIfChangedLocked` hashes the file's contents, not its mtime. The
scheduler polls every 30 seconds; `List`, `Upsert`, `Propose`, `Remove`, and
`RunNow` also reload under the lock before operating. Do not add an mtime gate:
same-size edits within one timestamp tick must still be detected.

Unreadable files and invalid JSON preserve the last good in-memory schedule.
An individually invalid job in otherwise parseable JSON is dropped with a log.
`{"jobs": []}` is the recommended explicit clear. Actual Go decoding also accepts `{"jobs": null}`, `{}`, and a root `null` as valid empty schedules; the Rust port preserves those inputs. Missing, empty, whitespace-only, truncated, or otherwise invalid documents retain the last good schedule. Missing IDs and timestamps are
filled in, duplicate IDs split, and completed rows written back so later reloads
do not mint fresh identities. Only arming/trigger changes reschedule existing
rows; a rename does not reanchor an interval. Next due times and the runs in
progress are in `jobs-state.json` (see “Restarts”);
a once trigger writes its disabled state to the spec when it fires.

## Restarts

`jobs-state.json` holds `{due: {id: {at, trigger}}, running: {id: startedAt}}`,
written only when it changes. The first good reload applies it: a due time that
passed while the hub was off fires once on the next tick, unless the trigger was
rewritten or the job is off; a run still listed as running is recorded as
`error` "interrupted" and is not run again, since an agent or a command may have
done half of it. An unreadable `jobs.json` at start leaves the state for the
reload that succeeds. A job whose method no longer exists can be turned off but
not on (`store_locked` skips `check_methods` for that write only).

Reload-before-write avoids overwriting edits already visible on disk. It is
not a cross-process lock on a user's editor: an edit racing after the reload
can still be replaced by the atomic save.

## Proposals and approval

`Propose` always creates a fresh ID, forces `enabled=false`, and stamps
`proposedBy` (default “an agent”). It never overwrites a row directly. A
proposal may name `replaces: <id>` of an existing APPROVED job (validated at
propose time; a proposal cannot target another proposal). Pending
proposals are capped at 20 and publish an informational `notifications.posted` targeting
Settings → Jobs. The label records who proposed it; it is not authenticated
identity or a permission field.

`IsProposal` also suppresses scheduling when a hand edit sets `enabled=true`;
`RunNow` refuses proposals. Approval is an owner-authorized upsert clearing
`proposedBy` and enabling the row, exposed by the desktop Jobs view, the native
Jobs screen and `workspacer jobs approve <id>`. When that upsert carries
`replaces`, the hub instead copies name/trigger/action onto the target in place
(keeping its id, createdAt, history and enabled state, so approving an edit
never resumes a paused job) and deletes the proposal row; no new `jobs.*`
method exists for it. `jobs.remove` of a job also drops proposals replacing it.

Since 2026-10-06 there is NO job authoring UI in either app: jobs are written
by agents via the app-owned `scheduled-jobs` collaboration skill
(`services/hub-rs/assets/skills/scheduled-jobs`, pointed at alongside spawn-agent
and project-brief by both installers) plus `propose_job`. The views only
approve/reject, pause/resume, run and remove. The power-down template chip was
removed with the editor; `contracts/job-preset-power-down.json` is still pinned
by the hub docs test. The facade's omission of upsert is a tool-design
constraint, not an OS boundary preventing an agent with host shell access from
editing the spec or invoking the owner CLI.

## The assistant's jobs (`createdBy: lookout`)

The Lookout writes jobs only through `lookout.jobWrite` / `lookout.jobRemove`
(tools `write_job`, `remove_own_job`), which call
`Service::assistant_write` / `assistant_remove` after `require_lookout`. The
facade refuses `propose_job` and `remove_job` from the Lookout session, and
fails closed: when `lookout.status` cannot answer, those two tools are
refused for any session with a retryable error.

- **The marker.** Such a job carries `createdBy: "lookout"`, and `validate`
  holds every row so marked to a spawn action with no context steps, no
  `host` and a `permissionMode` of default, plan or acceptEdits; it never
  takes `agents.jobFullAccess`. `validate` runs on what is stored: a new or
  edited row, a proposal, and the merged row an approved change produces
  (`validate(&updated)` before the merge commits). Reload validates every
  row too, but there a failing row is skipped and the next save drops it
  from the file: an invalid row that was stored would silently delete the
  user's job, so nothing invalid may be stored in the first place.
- **Only the hub sets it.** `store` never trusts `createdBy` in params: a
  `jobs.propose` row gets none, a new `jobs.upsert` row none, and an edit
  of an existing id keeps the stored row's. Only `assistant_write` passes
  `BY_ASSISTANT` (through `store_locked`). So the user editing the
  assistant's job keeps its limits; to widen it they make their own job.
- **Changes stay with their author** (`same_author`). A proposal whose
  `replaces` names an assistant job must itself be the assistant's, and the
  assistant may not propose changes to the user's jobs; checked at propose
  and again at approval.
- **On demand or scheduled.** A `manual` one is saved armed with no
  approval. A scheduled one is a normal proposal (`proposedBy` = the
  assistant's name) the owner approves; approval keeps the marker.
- **The cap.** At most 20 (`MAX_ASSISTANT_JOBS`) rows, proposals and
  proposed changes included; the count and the insert happen under one
  lock. A new scheduled change to a job replaces the assistant's change
  still waiting for that job; rewriting an on-demand job in place adds no
  row.
- **Not a fleet-wide boundary.** `remove_own_job` limits the Lookout. Other
  operator-tier sessions still have `remove_job`, which removes any job,
  the assistant's included.
- **Downgrade.** A hub from before `createdBy` reads the key as an unknown
  field: it logs "ambiguous spec" and keeps its last good schedule, so on
  a fresh start it runs no jobs from that file at all, until the
  assistant's rows (or just their `createdBy`) are removed or the newer hub
  runs again. It does not rewrite the file.

Tests: `jobs.rs` (`an_assistants_job_*`) and the Lookout's `tests.rs`
(`the_lookout_*job*`, `a_change_to_the_assistants_job_*`,
`created_by_is_the_hubs_to_set`, `the_assistants_proposals_count_*`).

## Retained CLI semantics and historical Go validation

`services/hub/cmd/workspacer/jobscmd.go` implements list, add, show, history,
run, approve, enable, disable, and remove. `add -f <file>|-` validates a JSON
spec before dialing. IDs may be unique prefixes. `splitPositionals` lets
connection flags occur after IDs; preserve its tests so a port flag cannot
silently target the default hub.

From `services/hub`, run:

```bash
go test ./internal/jobs
go test ./cmd/hub -run TestJobAdministrationRequiresActualOwner
go test ./cmd/workspacer -run 'SplitPositionals|ReadSpec|JobLines'
go test ./cmd/mcp -run 'TierToolFiltering|Job'
```

`services/hub/internal/jobs/docs_test.go` validates the JSON examples in
[the public jobs reference](../../../landing/docs.html#jobs), checks field
coverage, and pins hand-editing instructions. Its page checks skip if the
landing file is absent, so run them from this full checkout and inspect skips.
It does not prove every statement on that page or in this context document.

`services/hub/scripts/jobs-harness.mjs` runs a scratch hub and fake agent
provider for end-to-end scheduling tests. The Vite `/jobs-harness.html` uses
an in-memory backend for interactive editor checks. Neither should be described
as currently passing without running it against the current checkout.
