---
title: Agent shims (agents that survive engine restarts and crashes)
tags: [agent-shim, claudemon, process-lifecycle, update, crash-recovery, replay, unix]
related_paths:
  - "crates/workspacer-shim/src/lib.rs"
  - "crates/workspacer-shim/src/main.rs"
  - "crates/workspacer-shim/tests/shim.rs"
  - "services/claudemon/src/agent_shim.rs"
  - "services/claudemon/src/providers/claude_stream/driver.rs"
  - "services/claudemon/src/daemon/mod.rs"
  - "services/claudemon/src/session/store/lifecycle.rs"
  - "services/claudemon/tests/agent_shim_reattach.rs"
owner: Damien Touchette
last_reviewed: 2026-12-04
---

# Agent shims

Without shims an agent CLI is a child of the engine (claudemon, embedded in the
native app or `workspacer serve`), tied to it by `PR_SET_PDEATHSIG` on Linux
and a kill-on-close job on Windows (`tied_child.rs`, `provider_group.rs`). An
update or a crash of the app kills every agent; sessions come back Paused and
resume from the transcript, losing the turn in flight.

With shims each agent runs under its own `wks-shim` process
(`crates/workspacer-shim`), which owns the agent's stdin, stdout and stderr.
The engine is a client of the shim over a Unix socket. The engine can exit and a
new engine reconnects.

## Turning it on

`WORKSPACER_AGENT_SHIM` in the engine's environment (`agent_shim::configure`,
called from `daemon::run_controlled`):

| Value | Agents under shims | Orderly shutdown | Crash |
|---|---|---|---|
| unset, `0` | no | stops agents | kills agents |
| `1`, `on` | yes | stops agents (as before) | agents keep running |
| `detach` | yes | agents keep running | agents keep running |

A host can switch detach on just before an update restart with
`EmbeddedClient::set_detach_on_shutdown(true)` (returns whether shims are on).
`WORKSPACER_SHIM_BIN` overrides the binary (default: `wks-shim` beside the
running executable; Linux and macOS packages ship it there).
`WORKSPACER_SHIM_ORPHAN_SECS` (default 1800) is how long a shim waits for an
engine before stopping its agent. If the shim cannot start, the agent is spawned
directly, as before.

Scope today: Unix only, Claude stream sessions only (`claude_stream::driver`).
Codex app-server, Claude PTY and the other managed providers still spawn
directly. Windows needs named pipes, ConPTY ownership in the shim and breakaway
from the engine's kill-on-close job.

## Files

- State: `<db dir>/agent-shims/<session id>.<8 hex>/`, 0700. Holds `journal`,
  `shim.json` (`ShimInfo`: pids, socket), `engine.json` (`EngineRecord`: the
  driver's `SpawnConfig`, which includes the session's env and MCP URL, so it is
  owner-only) and `shim.log`.
- Binary: copied to `<db dir>/agent-shims/bin/<content hash>/wks-shim` and run
  from there (`install_binary`). Running shims then never pin a file in the
  install folder. The Windows update helper refuses to install while anything
  runs from the install folder, and macOS replaces the whole bundle.
- Sockets: `$XDG_RUNTIME_DIR/wks-shims/<hash of state root>/` or
  `$TMPDIR/wks-shims-<uid>/...`, falling back to `/tmp` when the path would be
  too long for a Unix socket.

## Shim lifetime

- `wks-shim run` forks. The launcher prints `ready <shim pid> <agent pid>` and
  exits, so the engine has no long-lived child. The daemon calls `setsid`. The
  readiness pipe must be close-on-exec, or the agent inherits it and the
  launcher waits for the agent to exit.
- The agent leads its own process group and on Linux has `PDEATHSIG` tied to
  the shim's main thread. When it exits the shim SIGKILLs the group (like
  `ProviderGroup`), drains output for up to 2 s, reaps it and sends `Exited`.
- `Stop {grace_ms}`: close stdin, wait for the grace, SIGTERM the group, wait
  2 s, SIGKILL. Once the agent is gone the shim deletes its state and exits.
  The engine sends `Stop` both to stop an agent and to release one that has
  already exited.
- With no engine connected for the orphan timeout, the shim stops its agent
  and cleans up.
- A newer connection takes over from an older one, which is closed.

## Journal and replay

Every byte on the agent's pipes is appended in order: stdout `o`, stderr `e`,
and stdin `i` (what the engine sent). A connection replays from an offset (the
engine always uses 0), then sends `Live`. The engine sends stdin as whole lines
(`write_loop`), so a crash never leaves half a line in the journal.

`claude_stream::reattach_session`:
1. registers the row as a live stream session (`register_managed`,
   transport, config root) and claims a generation;
2. seeds the pane from the CLI's transcript (`seed_resumed_history`) before
   connecting. Seeding after the replay could duplicate lines the CLI writes in
   between; seeding first risks missing one, which the transcript still holds;
3. `drive(...)` with `Reattach`. `replay_journal` runs stdout lines through the
   live `handle_line` against the real store but a scratch conversation and a
   scratch outbox. Stdin lines (`replay_sent`) do the following:
   - a user message marks the session busy;
   - a `control_response` unparks the request it answered;
   - a `wks-<n>` request continues the numbering and is re-armed if it is
     `initialize` or `interrupt`;
   - finally, any `control_response` the replay produced whose request id never
     appears on stdin is sent for real. That is an answer the old engine decided
     but never wrote, for example a yolo auto-allow.
4. The task fold starts empty: the replay rebuilds this life's tasks. A resumed
   session's earlier-life tasks are not rebuilt.

`daemon::reattach_shims` runs at boot after `hydrate` and before history,
persistence and readiness, and waits up to 20 s for replays. The order matters
for two reasons:
- Replay re-runs every frame, so nothing should be subscribed to session
  updates yet.
- The hub's first `agent_lifecycle::reconcile` sweeps MCP credentials for
  every session the engine does not report live (`session_facade.rs` `sweep`).
  A session reattached after readiness would lose its facade token.

If two shims are found for one session, the newest wins and the older is
stopped.

## Engine shutdown

`SessionStore::shutdown_children` skips shimmed sessions while detaching.
Their drivers are dropped with the runtime, and `ShimProcess::drop` sends
nothing. Without detach, `drop` writes a `Stop` on a blocking handle to the
same connection. Tokio's `OwnedWriteHalf` shuts the socket down when dropped,
which would beat that stop to the shim, so `write_loop` holds it in `Writer`,
which `forget`s it.

## Gotchas

- `systemd` services with the default `KillMode=control-group` kill shims on
  `systemctl restart`, because they are in the service's cgroup. Use
  `KillMode=process`, or start shims in their own scope, before relying on
  detach under systemd.
- Logging out ends the user's systemd manager unless lingering is on.
  Rebooting kills everything; recovery is the existing transcript resume.
- A shim keeps the whole journal on disk for the agent's life; there is no
  compaction yet. Replay time grows with session length.
- Hooks and MCP calls fail for the seconds the engine is down. The agent sees
  a tool error. Nothing retries mutating calls.

## Verification

- `cd crates/workspacer-shim && cargo test`: the real binary against shell
  agents (reconnect and replay, takeover, group kill, unattended exit, orphan
  timeout, offsets, protocol mismatch).
- `cd services/claudemon && cargo test --lib -- replay:: agent_shim::`: the
  replay rules.
- `services/claudemon/tests/agent_shim_reattach.rs` needs a built shim
  (`WKS_SHIM_TEST_BIN`, or a build in the crate's `target/`). Engine one parks
  an approval and is dropped; engine two reattaches, sees the card and answers
  it to the same CLI process. A second test checks that without detach a
  dropped engine still stops its agent. CI builds the shim first.
- Measured: a running shim is about 2.2 MB RSS (0.3 MB private); the release
  binary is about 0.5 MB.
