# Host work queue: resource-gated jobs and prompts across federated hosts

Status: in development on `feat/host-work-queue`. This file is the wire contract
the hub (`services/hub-rs`) and the native client (`apps/native`) build against.
Change it here first if the contract has to move.

## Goals

- A host runs agent prompts and shell scripts through a **queue** that admits
  work while the **resource gate** passes. No setting says how many agents a
  machine may run: its measured load decides.
- A submitter (a scheduled job, a prompt typed in a client, an agent) picks the
  **host**: this machine, a named federation peer, or `any` (best fit).
- Agents see every connected machine's load (the `list_hosts` tool) and
  decide where work goes.
- Clients show every host's resources and queue, and let the owner cancel
  queued work and tune the limits.

Non-goals for this iteration: bin-packing, preemption, moving running work,
automatic retry of work whose outcome is unknown, Electron desktop UI.

## Invariants (security and recovery)

1. A peer's advertised resources choose a target only. They never grant
   anything. The destination re-checks admission and authority on its own.
2. Work whose outcome is uncertain (the host restarted while it ran, the peer
   dropped during submit) becomes `unknown`. It is never re-run automatically,
   locally or elsewhere.
3. Shell items are host code. Submitting one requires the server owner (the
   same check as `jobs.upsert`), or a federation peer whose credential is this
   hub's own host token (see "Identity" below). Spawn items require the
   authority that `launch.spawn` requires for that caller.
4. The queue file is written atomically (0600 on POSIX), like `jobs.json`.
5. Remote submission goes through the existing qualified call
   `hub:<peer>/queue.submit`, only to peers with `dispatch: true`. Nothing new
   bypasses federation's credential checks.

## Resources: `hosts.resources`

The hub samples resources every 5 s. Linux PSI comes from `/proc/pressure/*`.
Elsewhere those fields are `null`, which means unknown, not zero.

`hosts.resources` RPC (any authenticated caller) and `hosts.resources` event
(published every 15 s, when gate state changes and when an overload starts,
ends or changes cause):

```json
{
  "host": "local-hub-name",
  "sampledAt": 1762300000000,
  "cpu":    { "model": "AMD Ryzen 7 7840U", "cores": 8, "load1": 1.2, "usagePct": 23.5, "usageAvgPct": 19.8, "pressureAvg10": 3.1 },
  "memory": { "totalMb": 31800, "availableMb": 12000, "swapTotalMb": 8192, "swapFreeMb": 8000, "pressureAvg10": 0.0 },
  "io":     { "pressureAvg10": 0.4 },
  "disk":   { "path": "/home/me/.config/workspacer-hub", "freeMb": 80000, "totalMb": 500000 },
  "system": { "os": "Arch Linux", "arch": "x86_64", "uptimeSec": 86400 },
  "overload": { "since": 1762299940000, "causes": ["cpu"], "memoryEases": false },
  "sessions": {
    "live": 5, "working": 2,
    "uses": { "cpuPct": 84.0, "memoryMb": 9100, "endedCpuPct": 0.0 },
    "heaviest": [
      { "sessionId": "…", "cpuPct": 75.0, "memoryMb": 6200, "processes": 14,
        "programs": [{ "name": "rustc", "count": 8, "cpuPct": 70.5, "memoryMb": 5100 }] }
    ]
  },
  "queue":  {
    "agentsRunning": 1,
    "shellSlots": 2, "shellRunning": 0,
    "queued": 3,
    "gate": { "open": true, "reasons": [] }
  }
}
```

- `usagePct` is the last 5 s; `usageAvgPct` is the mean of the last minute,
  `null` until 30 s have been sampled.
- `cpu.model` is `null` on Windows. `load1` is `null` there too.
- `sessions` counts every live session on the host, however it was started,
  and those mid-turn. `null` until counted, or on a hub without an engine.
  `queue.agentsRunning` counts only the queue's own running items.
- `overload` is `null` while the machine is not overloaded; see below.
- `sessions.heaviest` holds up to five sessions, those that use most CPU first
  (most memory first while memory is all that is short), each with its up to
  three heaviest programs. A session's use includes everything its agent
  started: builds, servers, shells. `sessions.uses` is what all of them use
  together. `cpuPct` is a mean of the last minute as a share of the whole
  machine, so it compares with `cpu.usageAvgPct`; `null` until measured. Both
  are `null` when the engine has not answered for a minute. `endedCpuPct` is
  the part of `usageAvgPct` that sessions which have ended since account for:
  without it a stop looks as if something else had used the CPU.
- Older hubs send `queue.agentSlots`, and none of `usageAvgPct`, `model`,
  `swap*`, `system`, `overload`, `sessions`, `sessions.uses`,
  `sessions.heaviest` or `history`. Clients ignore the first and
  read the rest as unknown.

`hosts.resources { "history": true }` adds the last ten minutes, one column per
metric, oldest first, all the same length (at most 120), `null` where a reading
is unknown. The event never carries it:

```json
"history": {
  "everyMs": 5000,
  "cpuPct": [null, 12.5], "memoryPct": [61.0, 61.2],
  "cpuPressure": [0.0, 0.3], "memoryPressure": [0.0, 0.0], "ioPressure": [0.1, 0.0]
}
```

`gate.reasons` holds human-readable strings such as
`"memory pressure 34.0 >= 25.0"` or `"available memory 700 MB < 1024 MB"`.
Any reason closes the gate. Unknown metrics never close it.

### Overload

`overload` says that the machine itself is short of something, since when, and
of what:

| Cause | Starts | Ends |
|---|---|---|
| `cpu` | `usageAvgPct` at 90 or more | below 80 for 6 samples (about 30 s), or once sessions that ended explain it: `usagePct`, and `usageAvgPct` less `endedCpuPct`, below 50 for 3 (15 s) |
| `memory` | for 3 samples: available memory below 5% of the total (4 GB on machines above 80 GB), or memory pressure at 25 or more. On macOS only the system's own critical memory pressure | neither for 6 samples |

`memoryEases` is true while memory is a cause but is free again, with twice the
room that counts as short and little pressure, until it is short once more: who
uses it now says nothing about who filled it.

It is apart from the gate, whose limits below are the owner's and say when new
work waits. An overload only informs: the hub never stops, slows or refuses a
session because of one, and there is no limit on how many run. A client shows
it and leaves the choice to a person.

## Queue limits (shared config, `queue.*` keys)

| Key | Default | Meaning |
|---|---|---|
| `queue.maxShell` | 2 | Concurrent shell items (0 pauses them) |
| `queue.maxCpuUsage` | 90 | One-minute mean CPU use (%); at or above closes the gate. 100 turns this off. The only CPU check on macOS and Windows, which have no PSI |
| `queue.maxCpuPressure` | 60 | PSI cpu some avg10 (%); at or above closes the gate |
| `queue.maxMemoryPressure` | 25 | PSI memory some avg10 (%) |
| `queue.minAvailableMemoryMb` | 1024 | |
| `queue.minFreeDiskMb` | 2048 | Free space on the hub state disk |

There is no agent limit. `queue.maxAgents` was removed: a config file that
still has it is read without complaint and the value ignored, and
`queue.setConfig` refuses it as an unknown setting.

## Queue items

```json
{
  "id": "q_01J...",
  "kind": "spawn" | "shell",
  "label": "nightly triage",
  "priority": 0,
  "state": "queued" | "running" | "done" | "failed" | "cancelled" | "unknown",
  "source": { "kind": "job" | "prompt" | "agent" | "remote", "jobId": "...", "origin": "peer-name-or-empty" },
  "spawn": { "provider": "claude", "acpAgent": "set for provider acp only", "cwd": "/abs/path", "prompt": "...", "model": "...", "effort": "...", "permissionMode": "...", "contextWindow": 1000000, "fullAccess": false, "worktree": false },
  "shell": { "command": "make test", "cwd": "/abs/path", "timeoutSec": 3600 },
  "enqueuedAt": 0, "startedAt": 0, "finishedAt": 0, "updatedAt": 0,
  "sessionId": "set once a spawn item started",
  "exitCode": null,
  "detail": "last line of output, refusal, or error (≤ 2000 bytes)",
  "waitReason": "why it is still queued: gate reasons, script limit, or the last agent is still being measured"
}
```

Exactly one of `spawn` or `shell` is present, matching `kind`.

`updatedAt` (ms) is bumped on every stored change (state, wait reason, session,
detail), so a client can order a `queue.list` row against a `queue.changed`
event: keep whichever has the larger `updatedAt`.

`spawn` fields reach `launch.spawn` unchanged: `permissionMode` passes through
as given (including `bypassPermissions` / `yolo`), and `contextWindow`
(positive integer, optional) is passed as `contextWindow`, so a queued launch
matches a direct one. `fullAccess: true` launches with `skipPermissions: true`
and drops `permissionMode` — the mapping inline jobs apply for
`agents.jobFullAccess`. A Codex item's `read-only` or `workspace` wins over it. Only the owner, or a peer presenting the destination's
host credential, may set it. `worktree: true` starts the agent on a branch of
its own in a new worktree, made on the machine that runs the item when its turn
comes. It is sent as `worktree` with `requireWorktree`: an item that cannot get
one fails with the reason, and never runs in the project folder instead. A hub
that does not know a `spawn` field refuses the submission, so an older peer never
ignores it. An `acp` item names one of the hub's own configured agents in
`acpAgent`. It runs only on the hub it was submitted to: a peer neither sends
nor accepts one, and `host: "any"` keeps it here.

Ordering is by higher `priority` first, then FIFO by `enqueuedAt`. A head item
that cannot start for a reason of its own kind does not block the other kind.

Agents start **one at a time**, at least 10 s apart (the window PSI averages
over), so each one's load reaches the gate before the next is admitted. That
is a pace, not a cap: on a machine with room, a long queue keeps starting.

When an item is finished:
- **shell**: from process start to exit (timeout kills it; the default
  `timeoutSec` is 3600, capped at 86400).
- **spawn**: from `launch.spawn` until the agent first becomes idle after its
  prompt (turn finished or waiting for input), or ends, or is stopped. The
  item is then `done` (`failed` if the spawn or prompt delivery failed, or the
  session ended with an error).

On hub start, items persisted as `running` become `unknown` with detail
`"hub restarted while running"`. Queued items survive restarts.

Retention: terminal items keep the newest 200; queued and running items are
never evicted.

Storage: `queue.json` next to `jobs.json` (else in the hub data dir), shape
`{"version": 1, "items": [...]}`. A file that cannot be parsed is renamed to
`queue.damaged-<ms>.json` (never overwritten) and the queue starts empty.

Identity (hub implementation notes):
- A federation peer reaches the destination over `/bus?peer=1` with a
  credential the destination issued, so the destination sees `federated: true`,
  `authenticated_host: false` (also for the host token), `trusted` only for the
  host token or an operator token, and `token_id` = that credential's
  fingerprint. The destination does not learn the peer's *name*.
- `source.kind` is stamped by the destination: a federated caller is always
  `remote` (its `source.origin` is the submitter's own display label, not
  verified); any other caller asking for `remote` gets `prompt`, and its
  `origin` is cleared. The remote submitter's credential fingerprint is stored
  with the item (never on the wire) and is what lets that peer cancel it.
- Remote shell (decision): a federated caller is never the server owner, but
  one whose `token_id` equals the fingerprint of the destination's own host
  token (`auth::fingerprint(options.token)`, and `trusted`, scope `operator`)
  is the owner's deliberate pairing of that peer with the host token, and may
  submit **shell** items (and `spawn.fullAccess`). An operator or other
  scoped token never qualifies, federated or not. The origin additionally
  requires its own caller to be the owner before forwarding a shell item.
- Spawn authority: the host or an operator credential (`trusted`, local or
  federated), or a scoped tier that lists `launch.spawn` (none today). Plugin
  connections are refused. The item's agent is started by the hub's own bus
  client with only `provider`, `cwd`, `prompt` (as the spawn `message`),
  `model`, `effort`, `permissionMode`, `label` and, for `source.kind == "job"`,
  `jobId`.
- Wire items always carry `sessionId`, `exitCode`, `detail` and `waitReason`
  (empty / `null` when not applicable).
- One hop only: a federated caller may submit, cancel, list and place only on
  the hub it is connected to (`host` other than local is refused, and
  `includePeers` / `queue.targets` show only that hub).

## RPCs

| Method | Auth | Params → Result |
|---|---|---|
| `hosts.resources` | authenticated | `{}` → resources object above |
| `queue.list` | authenticated | `{ "includePeers"?: bool }` → `{ "host": "...", "items": [...], "peers": [{ "peer": "name", "ok": bool, "error"?: "...", "items": [...] }] }`. Peer fan-out uses a 10 s per-peer budget; a failed peer costs only its rows. |
| `queue.submit` | spawn: as `launch.spawn`; shell: owner (or host-credential peer) | `{ "host"?: "" \| "local" \| "<peer>" \| "any", "kind", "label"?, "priority"?, "spawn"? \| "shell"?, "source"? }` → `{ "host": "<where it landed>", "item": {...} }`. `host` in the result is this hub's name for a local landing and the **configured peer name** for a remote one. |
| `queue.cancel` | owner, or the submitter's own peer credential for `source.kind == "remote"`; `host: "<peer>"` is owner only | `{ "id", "host"? }` → `{ "ok": true, "item": {...} }`. Only `queued` items can be cancelled; a running item is refused with a clear error. `host: "<peer>"` forwards to `hub:<peer>/queue.cancel`. |
| `queue.config` | authenticated | `{}` → `{ "maxShell": 2, ... }` (effective values) |
| `queue.setConfig` | owner | partial object of the keys above → effective config |
| `queue.targets` | authenticated | `{ "kind"?: "spawn" \| "shell", "provider"?, "cwd"? }` → `{ "targets": [ { "host": "local" \| "<peer>", "local": bool, "connected": bool, "dispatch": bool, "resources": {...} \| null, "providers": [{ "provider", "found", "authenticated" }], "cwds": ["/abs/..."], "eligible": bool, "score": number, "reasons": ["..."] } ], "best": "local" \| "<peer>" \| null }` |

Event `queue.changed`: `{ "item": {...} }` on every state change, so clients can
update without polling.

`host` semantics on submit: empty or `local` enqueues here. `<peer>` forwards
to `hub:<peer>/queue.submit` with `host: "local"` and
`source.kind = "remote"`, after checking the peer is configured, connected and
dispatch-enabled. `any` runs placement (same scoring as `queue.targets`) and
then behaves as local or `<peer>`.

Peer naming: `queue.list` → `peers[].peer`, `queue.targets` → `targets[].host`,
the submit result's `host`, and the `hub` field of forwarded `hosts.*` /
`queue.*` events all use the peer name as configured on *this* hub (never the
peer's own hub name). `local` is reserved for this machine in `queue.targets`
(and `local` / `any` cannot address a peer that happens to be named so).

Peer facts come from `hub:<peer>/hosts.resources` (cached from forwarded
events; asked with a 5 s budget when the copy is older than 30 s) and the
remote-dispatch readiness RPC `hub:<peer>/fleet.dispatchCapabilities`
(providers and directory choices, 10 s budget), all peers concurrently. This
host's readiness comes from the same probe in-process. A failed read becomes a
`reasons` entry (`resources: …`, `capabilities: …`) instead of an error.

Placement scoring (deterministic and explainable through `reasons`):
- Ineligible: not connected, not dispatch-enabled (peers), provider not
  installed or logged in (spawn), cwd not among the host's directory choices
  (peers; local always accepts an absolute existing cwd).
  - A peer's login must be confirmed (`authenticated: true`, the remote
    dispatch bar); locally an unconfirmed login (`null`) is still eligible,
    and a hub without a readiness probe stays eligible with the reason
    `provider readiness not probed on this host`.
  - Without `provider`, any ready provider will do. `kind` defaults to
    `spawn`.
  - For `any`, a cwd that only this machine has keeps local eligible; peers
    lacking it are merely ineligible, and placement fails only when no host
    at all is eligible (the error lists each host's reasons).
  - Unknown resources (peer read failed) keep an otherwise eligible peer
    eligible but rank it last.
- Among eligible hosts, in order: accepting work (gate open and, for shell,
  below the script limit) beats not accepting; more **headroom**; lower
  `queued`; lower memory pressure; local beats remote (then peer name,
  ascending).
- **Headroom** is free cores (`cores` x idle share, from `usageAvgPct`, else
  `usagePct`), held down to free memory at 2 GiB per core, minus `queued`,
  rounded to whole cores. An unmeasured metric never counts as free. The
  number of agents running plays no part.
- `score` folds those tiers into one number (`1 + 10⁷·accepting +
  10⁴·headroom + 100·(99 − min(queued, 99)) + 0.99·(100 − memPressure)`,
  2 decimals); ineligible hosts score 0.
- `reasons` states the numbers: `accepting work`, `5.2 cores free`,
  `11.7 GB memory free`, `0 queued`, `memory pressure 0.4`.

A forward to a peer that fails before it is sent says `was not sent`; a
definite refusal by the peer says `peer <name> refused …`; a timeout or a
dropped link while the call was in flight says **the outcome is unknown** and
is never retried (check `hub:<peer>/queue.list` first).

## Project links: the same project on different machines

Paths differ between machines (`/home/dj/code/app` versus `/Users/dj/code/app`),
so the origin translates the submitter's local cwd into each peer's own path
before checking eligibility or forwarding.

**Directory identity.** Each directory choice a host advertises (the
`fleet.dispatchCapabilities` cwds, and `queue.targets[].cwds`) gains:

```json
{ "path": "/Users/dj/code/app", "name": "app", "remote": "github.com/dj/app", "git": true, "source": "project" }
```

- `source` is `project` (configured), `active` (a live session's folder) or
  `recent`: one of the 20 folders used last by paused and ended sessions, so a
  machine where nothing runs still offers its folders. A linked worktree's
  session counts for its main checkout. A `recent` folder matches by `remote`
  only when no other choice has that remote.
- `name` is the final path component.
- `remote` is the normalized `origin` URL, or `null` when there is none.
  Normalizing lowercases the host, drops the scheme, `user@` and a trailing
  `.git` or `/`, and turns scp form `git@host:owner/repo` into
  `host/owner/repo`. So `git@github.com:DJ/app.git` and
  `https://github.com/DJ/app` are equal. The owner/repo case is kept.
- Older peers send no `name` or `remote`; the client derives `name` from the
  path and treats `remote` as unknown.
- Only a repository root (`git: true`) reports a `remote`. A folder inside a
  repository is not that repository, and giving it the root's identity would
  make the root ambiguous. The probe is `git config --get remote.origin.url`,
  bounded at 3 s, run for all roots concurrently; any failure is `null`.
  Credentials in the URL never leave the host (`user@`/`user:pass@` is
  dropped). Local remotes (`file://`, plain paths) are `null`.

`queue.targets[].cwds` becomes an array of these objects. Clients must still
accept a plain string array from older hubs.

**Resolution** of a local cwd `C` for peer `P`, first match wins. A pure
function returns `{ "path", "via": "exact" | "link" | "remote" | null, "suggestions": [...] }`:

1. `link`: the owner saved a link for (`C`, `P`), and that path is still among
   P's directory choices. A saved link whose path vanished is reported in
   `reasons` and resolution continues.
2. `exact`: `C` itself is among P's choices.
3. `remote`: `C` has a remote, and exactly one of P's choices has the same
   normalized remote. That path is used automatically. If two or more match,
   the result is ambiguous: none is used, and all of them are listed as
   suggestions.
4. Otherwise nothing is used. `suggestions` lists P's choices with the same
   `name`, with `"why": "name"`, plus ambiguous remote matches with
   `"why": "remote"`. A name match is never used without a saved link.

Placement (`any`) and named-peer submits (`host: "<peer>"`, including jobs)
resolve the cwd this way. They forward the **translated** path. For spawn the
translated path goes in `spawn.cwd`, for shell in `shell.cwd`. The original
local path is recorded as `source.originCwd`. An ineligible peer's `reasons`
reads `cwd /a/app has no match on mac (suggested: /Users/dj/app — link it in
Hosts → Projects)`. Local items never translate. A named-peer submit with no
resolution is refused with that same message. The peer still re-checks that
the folder exists.

When a named peer's directory choices cannot be read at all (an older peer,
no execution host, a failed probe), the saved link is forwarded if there is
one, otherwise the cwd as given, and the peer's own existence check decides,
as before project links. An eligible peer resolved by `link` or `remote` also
gets the reason `cwd <C> runs in <path> (<via>)`; a stale link adds `saved
link <path> is no longer among this host's directory choices`.

`queue.targets` with a `cwd` returns, per target, `resolvedCwd`,
`resolvedVia` and `suggestions` alongside `eligible`, `score` and `reasons`.
The local row reports its own cwd with `resolvedVia: "exact"` when that
directory exists, else `null`; without a `cwd` all three are `null`/`[]`.

**Storage.** Links are stored on the origin hub, in `project-links.json`
next to `queue.json`, written atomically with mode 0600:

```json
{ "links": [ { "localPath": "/home/dj/code/app", "peer": "mac", "peerPath": "/Users/dj/code/app", "createdAt": 0 } ] }
```

The key is (`localPath`, `peer`). `localPath` is stored canonicalized when it
exists on this host (else as given, trailing separators dropped); `peerPath`
is stored as given, since only the peer can canonicalize it. `peerPath` is
absolute in any OS's form (`/x`, `C:\x`, `\\server\x`). At most 1000 links.

**RPCs**

| Method | Auth | Params → Result |
|---|---|---|
| `projectLinks.list` | authenticated | `{}` → `{ "links": [...] }` |
| `projectLinks.matrix` | authenticated | `{}` → `{ "projects": [ { "path", "name", "remote", "peers": [ { "peer", "connected", "resolved": { "path", "via" } \| null, "suggestions": [ { "path", "why" } ], "choices": [ {directory…} ] } ] } ] }` for every local project (configured projects plus live local cwds) against every configured peer. The 10 s per-peer budget applies; an unreachable peer has `connected: false` and an empty `choices`. |
| `projectLinks.set` | owner | `{ "localPath", "peer", "peerPath" }` → `{ "links": [...] }`. `peerPath` must be absolute; it is not required to be among the peer's current choices (the peer may be offline). |
| `projectLinks.remove` | owner | `{ "localPath", "peer" }` → `{ "links": [...] }` |

Event `projectLinks.changed`: `{ "links": [...] }`, published only when a
call changed something (saving the same `peerPath` again, or removing a link
that is not there, succeeds without an event). It is not forwarded over
federation.

`projectLinks.matrix` details: the local projects also include every
`localPath` a saved link names (with `"source": "link"`), so a link to a
folder that is no longer configured or live stays visible and removable.
Each peer row also carries `link` (the saved `peerPath` or `null`) and, when
a connected peer's choices could not be read, `error`. A federated caller
gets no peer rows.

## Federation

`FORWARD_TOPICS` gains `hosts.*` and `queue.*`. Forwarded events carry the
configured peer name in `hub` as today. A peer linked twice (two names, same
URL) forwards each event once per link. Clients may cache peer resources from those events,
but placement still asks `hub:<peer>/hosts.resources` (5 s budget) when its
cached copy is older than 30 s.

## Jobs integration

A job spec gains two optional fields:

- `host`: `""` (default: run inline as today) | `"local"` | `"<peer>"` | `"any"`.
- `priority`: integer, default 0. Used only when `host` is set.

When `host` is set, a due run (spawn or shell action) submits a queue item
instead of executing inline. The run's history row is `ok` with detail
`queued <itemId> on <host>`, or `error` if submission failed. Context steps
still run locally first, and their output is rendered into the prompt before
submission. If an item this job submitted is still `queued` or `running` on
the target, the due run records `skipped` (the overlap rule now covers the
whole item lifetime). `call` actions do not take `host`, and still reject
`hub:` and `jobs.*`.

Hub implementation notes:
- `host` is validated as `""`, `local`, `any` or a peer-name-shaped string
  (letters, digits, `-`, `_`); `priority` is an integer in ±1 000 000.
  Approving a proposal that `replaces` a job carries both fields over.
- The scheduler submits with the owner's authority through the same routing
  as `queue.submit` (`source: {kind: "job", jobId}`, `label` = job name).
  `agents.jobFullAccess` is read at fire time and mapped to
  `spawn.fullAccess`, so a queued spawn launches exactly like an inline one.
  On a peer that requires the host-credential pairing.
- `<host>` in the history detail is `local` or the peer name.
- Overlap: the scheduler remembers the last `(host, itemId)` per job (in
  memory). Local items are also found by `source.jobId`, which survives a hub
  restart; a remote item is looked up with `hub:<peer>/queue.list` (10 s). A
  peer that cannot be asked counts as still running: `skipped` with the reason.
  After a hub restart the remote tracking is lost, so the first fire may
  submit while an older remote item still runs.
- A submission whose outcome is unknown is an `error` row, not retried.

## Agents: `list_hosts`

The MCP tool `list_hosts { cwd?, provider? }` is `queue.targets` for
agents: one row per machine (this one and every configured peer) with its
load, live sessions, whether it can take an agent and why, whether it is
over its limits (`busy`: its gate is closed; it still can), and, with `cwd`,
the matching folder there. `suggested` is placement's `best`. The agent then
passes the row's `hub` and `cwd` to `spawn_agent`. It only informs: nothing
is reserved, and the destination checks authority itself.

## Clients

Native (`apps/native`):
- **Hosts view**: one card per host (local and peers) with CPU, memory and
  disk gauges, ten-minute graphs, pressure, live sessions, gate state and
  reasons, and that host's queue (cancel for queued items). Owner can edit the
  local limits.
- **Launch**: a host picker (This machine / each dispatch-enabled peer /
  Best fit) and, for non-local or "queue" launches, submission through
  `queue.submit` with `kind: "spawn"`. The cwd choices come from the selected
  target's `cwds`.
- **Jobs**: show a job's `host` and `priority`. Approving or editing preserves
  them, which is already true because rows round-trip unknown fields.
