---
title: What each session uses of its machine
tags: [claudemon, processes, process-group, cpu, memory, load, macos, windows]
related_paths:
  - "services/claudemon/src/session_load/mod.rs"
  - "services/claudemon/src/session_load/table.rs"
  - "services/claudemon/src/session_load/end.rs"
  - "services/claudemon/src/daemon/api/load.rs"
owner: Damien Touchette
last_reviewed: 2026-12-29
---

# What each session uses of its machine

`GET /sessions/load` on the engine answers with every session that has
processes here: CPU in cores, memory, how many processes, and the heaviest
programs by name. `session_load/mod.rs` decides whose a process is and does the
sums; `session_load/table.rs` reads the process table of each platform.

## Whose a process is

`session_load::note_agent(session, pid)` is called wherever the engine starts or
picks up again an agent process: `AgentProcess::spawn`, `shim::wire`,
`pty::spawn_agent`, Codex's `OwnedAppServer::spawn` and OpenCode's `serve`. **A
new way to start an agent must call it too**, or its use is nobody's.

From there: the nearest ancestor that belongs to a session, else a shared
process group, and what was a session's stays its until it exits. None of these
is enough alone. Claude Code runs every command in a process group of its own,
and a background server loses its parent.

- The engine and every process above it are nobody's, also when an agent
  started them (an agent that develops this app does).
- A shim outlives its agent and still names the pid, so on reattach only the
  shim's own child is taken (`note_shims_agent`).
- What an agent happens to start first for everybody (a tmux server, a Gradle
  daemon) counts as its own.
- A pid is always kept with its start time. Pids are reused, and Windows keeps
  the number of a parent that is gone.
- The engine's own group is never a session's: an agent started without a group
  shares it with the app and what the desktop started beside it.
- Something started in a new group, whose parent was gone before the first read
  after it, is missed.

## CPU

- A build is compilers that live shorter than the time between two reads. Their
  time is in the parent that waited for them (`waited`; Linux and macOS). What a
  parent collects includes what was counted while the child ran, so `used`
  subtracts that. Windows has no such number, and short processes there are
  missed.
- `proc_pid_rusage` counts in Mach time: on Apple silicon not nanoseconds.
- Nothing is read until somebody asks (the hub does, every 5 s; with no agent
  that costs nothing), and use is the difference between two
  calls: the first says `null`, and so does the first after a minute without.

Memory is each process's own (Linux: resident less shared; macOS: footprint;
Windows: private bytes), so a sum does not count one program's code many times.

## Ending what an agent leaves running

An agent that ends takes its own process group along, not the builds and
servers it ran in others. `sessions.signal {signal: "SIGTERM", processes: true}`
(`POST /sessions/:id/signal`) ends those too; without the flag nothing changes,
so archiving and handoff leave a dev server alone. In the app only a Stop the user confirmed sends it.

`end.rs` names the session's processes **before** the agent is told to end:
afterwards nothing says whose a process is. What still runs after 3 s gets
SIGTERM, and 5 s later SIGKILL (Windows has no asking, so only the second). The
pid and start are read again right before each signal. A session continued in
those seconds starts new processes, which are not on the list and are left
alone. For that the session's pre-warm is discarded first: a resume would adopt
a process already listed. A Paused session has no agent to end, so the hub sends
`only_processes`; the plain signal would also end it in the engine, which a stop
without `processes` does not. If the engine exits within those eight seconds,
what is left keeps running. The answer comes at once; the ending goes on behind it.
