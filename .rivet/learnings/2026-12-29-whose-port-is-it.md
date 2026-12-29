---
title: A listening port is traced to its session by environment, to its terminal by ancestry
date: 2026-12-29
confidence: high
suggested_doc: hub-process-supervision
related_paths:
  - services/hub-rs/src/services/sessions/running_servers.rs
  - services/hub-rs/src/services/topology/idle_host.rs
promoted: false
---

# Whose port is it

`sessions.servers` (hub `src/services/sessions/running_servers.rs`) says which
session or terminal a listening port belongs to. What was not obvious:

- Ancestry alone is not enough. An agent's tool call ends and its background
  server is re-parented to init, but it keeps `WORKSPACER_SESSION_ID` in its
  environment. A terminal's shell has no such variable on purpose: the
  `workspacer` command acts as the session named there. Terminals are found by
  ancestry from `shell_jobs::shell_pid`.
- Agent CLIs listen too (editor bridges, app servers). A direct child of the
  hub, or of a `wks-shim` (the default), is the agent itself, and `claude` and
  `codex` are known by name. On Windows the shim listens as well, with the
  session's environment.
- One listening socket can be held by several processes (`uvicorn --reload`,
  pre-fork servers). The server is the one whose parent does not hold it.
- A session whose folder is the home folder would claim every desktop program,
  so a working directory proves nothing there.
- A dead parent's process id is reused, on Windows soon: a parent must have
  started before its child.
- `netstat` prints states in the system's language. A listener is the row whose
  foreign address is `0.0.0.0:0` or `[::]:0`.
- The browser pane's Chromium runs on the hub's machine, so `localhost` in it is
  the hub's, also from a client elsewhere.
