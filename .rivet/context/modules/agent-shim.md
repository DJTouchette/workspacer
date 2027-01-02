---
title: Agent shims (agents that survive engine restarts and crashes)
tags: [agent-shim, claudemon, process-lifecycle, update, crash-recovery, replay, unix, windows, conpty]
related_paths:
  - "crates/workspacer-shim/src/lib.rs"
  - "crates/workspacer-shim/src/main.rs"
  - "crates/workspacer-shim/tests/shim.rs"
  - "crates/workspacer-shim/tests/portable.rs"
  - "services/claudemon/src/agent_shim.rs"
  - "services/claudemon/src/providers/claude_stream/driver.rs"
  - "services/claudemon/src/daemon/mod.rs"
  - "services/claudemon/src/session/store/lifecycle.rs"
  - "services/claudemon/src/providers/mod.rs"
  - "services/claudemon/src/wrapper/pty.rs"
  - "services/claudemon/tests/agent_shim_reattach.rs"
  - "services/claudemon/tests/agent_shim_relaunch.rs"
  - "services/claudemon/tests/agent_shim_portable.rs"
  - "apps/native/src/ui/shell/updater.rs"
owner: Damien Touchette
last_reviewed: 2026-12-22
---

# Agent shims

Without shims an agent CLI is a child of the engine (claudemon, embedded in the
native app or `workspacer serve`), tied to it by `PR_SET_PDEATHSIG` on Linux
and a kill-on-close job on Windows (`tied_child.rs`, `provider_group.rs`). An
update or a crash of the app kills every agent; sessions come back Paused and
resume from the transcript, losing the turn in flight.

With shims each agent runs under its own `wks-shim` process
(`crates/workspacer-shim`), which owns the agent's stdin, stdout and stderr.
The engine is a client of the shim over a Unix socket (Windows: loopback TCP
with a token). The engine can exit and a new engine reconnects.

A service manager that ends a service's whole cgroup or process group ends the
shims with it. The units `workspacer service` writes say `KillMode=process` and
`AbandonProcessGroup` for that reason ([the hub as a service](workspacer-serve-cli.md#the-hub-as-a-service)).

## Turning it on

Shims are on by default wherever `wks-shim` sits beside the running executable
(every package ships it, the server download too, but not the bare
`workspacer-claudemon-*` one; a Windows `install-cli` copies
it along with the command). `WORKSPACER_AGENT_SHIM` in the engine's
environment (`agent_shim::configure`, called from `daemon::run_controlled`):

| Value | Agents under shims | Orderly shutdown | Update restart | Crash |
|---|---|---|---|---|
| unset, `1`, `on` | yes | stops agents | agents keep running | agents keep running |
| `detach` | yes | agents keep running | agents keep running | agents keep running |
| `0`, `off` | no | stops agents | stops agents | kills agents |

The native updater calls `embedded::keep_agents_through_restart()` (which sets
`agent_shim::set_detach_on_shutdown(true)`) in `quit_for_update`, once the
install helper confirms it is waiting. From then on, however the app closes,
the helper installs, so detaching there is right even if the unsaved-edits
guard delays the close.
On macOS and Linux, choosing Keep editing at that guard withdraws the update
(`Workspace::cancel_update`): it disarms the relaunch watcher and calls
`embedded::stop_keeping_agents()`, which restores the detach setting recorded
when it was turned on, so a later plain quit stops agents again (the Windows
helper cannot be cancelled, so nothing changes there). On macOS and Linux the
install itself (the folder or file swap) runs in the quit hook after
`backend.stop()` has returned. Running shim processes are unaffected by the
rename: the old install, including its `wks-shim`, stays on disk as
`.<name>.previous`.
`WORKSPACER_SHIM_BIN` overrides the binary. `WORKSPACER_SHIM_ORPHAN_SECS`
(default 1800) is how long a shim waits for an engine before stopping its
agent. If the shim cannot start (no binary in a dev build, for one), the agent
is spawned directly, as before.

## What runs under a shim, and how it is picked up

`providers::reattach_session` dispatches on the engine record's
`(provider, transport)`:

| Record | Process | Reattach |
|---|---|---|
| `claude`/`stream` | Claude CLI, stream-json | journal replay (below) |
| `antigravity`/`acp` | `agy acp` | journal replay |
| `pi`/`rpc`, Copilot turns | the turn process | journal replay |
| `codex`/`appserver` | `codex app-server` | reconnect its websocket, rejoin the thread, add what the chat lacks from the rollout |
| `codex`/`fallback` | Codex TUI (rollout tailing) | the PTY plus the rollout |
| `opencode`/`serve` | `opencode serve` | reconnect over HTTP, seed history from `GET /session/{id}/message` |
| `codex`/`tui`, `opencode`/`attach` | companion TUIs | wired to their server's session (`is_companion_shim`) |
| `pi`/`tui` | hybrid Pi TUI | the PTY, still takes prompts |
| native `pty` | any terminal agent | PTY replay tail (512 KiB) and hook state from `Db::hooks_since_start` |

Terminal agents run on a terminal the shim allocates (`--pty CxR`: `openpty`
on Unix, ConPTY on Windows); `PtyHandle` has a `Shim` backend beside `Local`.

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
  too long for a Unix socket. On Windows the shim listens on `127.0.0.1:0`;
  `shim.json` holds that address as `socket` and a 128-bit `token` (from std's
  random hash keys) that every `Hello` must carry. The state folder is in the
  user's profile, whose ACL keeps other users from reading the token.

## Shim lifetime

The platform code is `mod sys` in `crates/workspacer-shim/src/main.rs`; the
rest of the shim is shared.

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
- A shim killed with its agent leaves its state. At start the engine reads the journal
  of a dead one before it removes it (`claudemon-chat-store`). A folder without
  `shim.json` is a launch the engine died in: no journal means the agent never started,
  and the engine makes the file itself so that it cannot any more (`settle_start`).
- With no engine connected for the orphan timeout, the shim stops its agent
  and cleans up.
- A newer connection takes over from an older one, which is closed.

On Windows:
- `run` re-executes itself as `daemon` with `DETACHED_PROCESS |
  CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW`, trying
  `CREATE_BREAKAWAY_FROM_JOB` first (the engine may sit in a kill-on-close job)
  and retrying without it if the job forbids breakaway. The launcher reads one
  line, not to EOF: the agent can inherit a copy of the pipe.
- The agent starts suspended, goes into a kill-on-close job only the shim
  holds, then resumes (pipes: Toolhelp finds the one thread, as in
  `pty_windows_job.rs`; ConPTY: the thread handle from `CreateProcessW`). The
  job is the process group: `Stop` and the after-exit sweep use
  `TerminateJobObject`, and a dead shim takes the job with it.
- There are no signals. SIGTERM and SIGKILL end the job; SIGINT on a terminal
  writes Ctrl-C (`0x03`) to the console; others are ignored.
- ConPTY output only ends once `ClosePseudoConsole` runs, which the shim calls
  after the agent exits while its readers still drain.
- `.bat`/`.cmd` agents (npm shims) run through `cmd.exe /d /s /c`.
- The shim links the C runtime statically (`crates/workspacer-shim/.cargo/
  config.toml`), because it runs from its copy in the app data folder, away
  from the DLLs shipped beside the app. That config only applies when cargo
  runs inside the crate's directory, so build it from there.

## Journal and replay

For the stream transports (Claude, Antigravity, Pi RPC, Copilot turns), every byte on the agent's pipes is appended in order: stdout `o`, stderr `e`,
and stdin `i` (what the engine sent). A connection replays from an offset, then
sends `Live`. The engine asks from 0, except when it takes back a Claude
stream agent (`attach_condensed`): then it reads the journal file itself and
asks only for what follows the last whole record it read. Any mismatch (an
offset refused or not continued exactly, a journal the shim reports incomplete,
no file) means a second connection from 0. The engine sends stdin as whole lines
(`write_loop`), so a crash never leaves half a line in the journal.

A terminal's journal (`--pty`) is trimmed as it grows; no other journal ever
is, since a protocol record counts from its first line. Once the file passes
8 MiB (`TRIM_AT`), a thread copies its last records, those holding 1 MiB of
output, to `journal.trim` and renames that over `journal` (`trim` in the
shim's `main.rs`, `journal::plan_trim` in its library):
- The file keeps the same format. The last bracketed-paste switch that was cut
  goes in front as an ordinary stdout record, so `replay_tail` finds it.
  Anything else `replay_tail` learns to preserve must be carried there too.
- Offsets go on as if nothing was cut: the shim knows in memory which offset
  the file starts at (`State::base`). From an offset that is gone, the replay
  starts at the oldest record left.
- Engines need to know nothing of it (they ask a terminal's shim from 0 and
  ignore `at`), so any engine works with any shim. A shim started before this keeps growing its
  journal until its shell ends.
- No trim ends while a client is being replayed to; it is tried again after.
  A trim that fails leaves the old journal in use, and is tried again 8 MiB
  later.
- The state lock is held only to copy what came during the copy and to swap
  the files. Windows cannot rename over an open file, so the shim closes its
  own handle first, and opens the old journal again if the rename fails.

`claude_stream::reattach_session`:
1. registers the row as a live stream session (`register_managed`,
   transport, config root) and claims a generation;
2. seeds the pane from the CLI's transcript (`seed_resumed_history`) before
   connecting. Seeding after the replay could duplicate lines the CLI writes in
   between; seeding first risks missing one, which the transcript still holds;
3. reads the journal through `WithoutSpentDeltas`, which drops the streamed
   deltas (most of the bytes) of every message but the last to start, without
   parsing them. The last one's are state the live driver goes on from
   (`message_began`, `thinking_streamed`). A new use of deltas in `handle_line`
   or `translate` that outlives the next `message_start` must be kept there too;
   `a_replay_without_spent_deltas_ends_where_the_whole_one_does` compares both.
4. `drive(...)` with `Reattach`. `replay_journal` runs stdout lines through the
   live `handle_line` against the real store but a scratch conversation and a
   scratch outbox. Stdin lines (`replay_sent`) do the following:
   - a user message marks the session busy;
   - a `control_response` unparks the request it answered;
   - a `wks-<n>` request continues the numbering and is re-armed if it is
     `initialize` or `interrupt`;
   - finally, any `control_response` the replay produced whose request id never
     appears on stdin is sent for real. That is an answer the old engine decided
     but never wrote, for example a yolo auto-allow.
5. The task fold starts empty: the replay rebuilds this life's tasks. A resumed
   session's earlier-life tasks are not rebuilt.

`daemon::reattach_shims` runs at boot after `hydrate` and before history,
persistence and readiness, and waits up to 20 s (`REATTACH_LIMIT`) for replays
from journals. An OpenCode and a Codex app-server have none: the server must
answer, and one that hangs or is busy (OpenCode over a minute on its first use of
a config folder) does not. It gets 3 s (`ANSWER_LIMIT`, `providers::must_answer`)
and then goes on behind boot; its row meanwhile says what the last engine knew,
`responding` when it was at work. A message an OpenCode gets meanwhile is on
record and in the chat at once. A Codex that has not answered its
`thread/resume` after 2 s has its chat brought up to its rollout first. The saved
chats are all read before the first driver starts (`open_picked_up`): each read
on its own would wait for a `chats.db` that another program keeps.
The order matters for two reasons:
- Replay re-runs every frame, so nothing should be subscribed to session
  updates yet.
- The hub's first `agent_lifecycle::reconcile` sweeps MCP credentials for
  every session the engine does not report live (`session_facade.rs` `sweep`).
  A session reattached after readiness would lose its facade token.

If two shims are found for one session, the newest wins and the older is
stopped.

An agent told to stop is never reattached. It takes up to the stop's grace to
go (a Claude CLI flushes its transcript for a second or more), and an app
closed and opened again at once finds its shim still there. Taking it back
made the hub see the session live and then see it end by itself, which marks
it `ended` for good. So `ShimProcess` writes an empty `stopping` file
(`STOPPING_FILE`) into the shim's directory before every `Stop`, and
`agent_shim::see_off_stopping` stops such an agent once more and drops it from
the shims to reattach: its session stays stopped, and reads Paused. A resume
of that session waits for the old agent to be gone (`last_agent_gone`), since
both would write one transcript. A detaching engine (an update restart) sends
no `Stop`, so its agents carry no mark.

## Engine shutdown

`SessionStore::shutdown_children` skips shimmed sessions while detaching.
Their drivers are dropped with the runtime, and `ShimProcess::drop` sends
nothing. Without detach, `drop` writes a `Stop` on a blocking handle to the
same connection. Tokio's `OwnedWriteHalf` shuts the socket down when dropped,
which would beat that stop to the shim, so `write_loop` holds it in `Writer`,
which `forget`s it.

A host whose start fails (`serve` gives it 45 s, the app 90 s), or whose hub
fails under it, shuts down through `backend::failed`, which detaches: nobody
asked for the agents to stop, and the next start finds them again. The user
stopping a start stops them.

A driver dropping its end of the agent's stdin while the engine detaches must
not reach the agent as EOF: `write_loop` sends `CloseStdin` only when not
detaching. Without that check an update restart ended every agent that treats
stdin EOF as "quit" (most do), and the portable reattach test caught it.
The same holds the other way: the runtime may drop the reading task before the
driver, which must not read that as the agent's end and stop it. So the reading
task holds its pipe in `Output`, which is `forget`ed unless the agent really
ended, and `ShimProcess::exited` waits forever once nobody watches any more.

## Gotchas

- `systemd` services with the default `KillMode=control-group` kill shims
  when the hub crashes and on `systemctl restart`, because they are in the
  service's cgroup. Use `KillMode=process`, as the unit in
  `docs/background-agents-cli.md` does.
- Logging out ends the user's systemd manager unless lingering is on.
  Rebooting kills everything; recovery is the existing transcript resume.
- A stream agent's shim keeps the whole journal on disk for the agent's life,
  so its replay time grows with session length. A terminal's is trimmed (see
  above), and the engine replays the last 512 KiB of its output.
- Codex app-server approvals that were pending when the engine went away are
  lost (the server's request went to the old connection). OpenCode is asked
  for its open ones (`GET /permission`). Its events emitted during the gap are
  not replayed; history is re-read.
- A Codex fallback (TUI) session assumes its instructions were already sent.
- A Windows engine in a job that forbids breakaway still starts shims, but
  closing that job kills them.
- Hooks and MCP calls fail for the seconds the engine is down. The agent sees
  a tool error. Nothing retries mutating calls.

## Verification

- `cd crates/workspacer-shim && cargo test`: `tests/portable.rs` runs the real
  binary against the `test_agent` example on every platform (drive and replay,
  exit codes, the job/group kill of a grandchild, a wrong token, the orphan
  timeout, a terminal agent); `tests/shim.rs` adds the Unix shell-agent cases
  (takeover, offsets, protocol mismatch, signals and window changes).
- `cd services/claudemon && cargo test --lib -- replay:: agent_shim::`: the
  replay rules and the default mode.
- `services/claudemon/tests/agent_shim_portable.rs` (all platforms) and
  `agent_shim_reattach.rs` (Unix: Claude approval, Codex app-server, OpenCode
  serve plus attach, hybrid Pi TUI, native PTY) need a built shim:
  `cargo build --bins --examples` in the shim crate, or `WKS_SHIM_TEST_BIN`.
- `services/claudemon/tests/agent_shim_relaunch.rs` (all platforms, same
  build): an engine started while the last one's agent is still stopping. The
  `test_agent` example plays the Claude CLI there (`TEST_AGENT_CLAUDE=<dir>`).
- CI: the shim's own tests run in `crates` (Linux), `hub-macos` (when the shim
  or engine changed) and `shim-windows`; the last also runs the engine's portable, relaunch and
  failed-start tests on Windows; `claudemon` runs the rest.
- Cross-checking Windows from Linux: install `mingw-w64`, then
  `cargo check --target x86_64-pc-windows-gnu --all-targets` in the shim and
  in claudemon.
- Measured: a running shim is about 2.2 MB RSS (0.3 MB private); the release
  binary is about 0.5 MB.
