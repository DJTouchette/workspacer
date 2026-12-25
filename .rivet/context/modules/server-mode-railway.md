---
title: "Server mode (sleep-on-idle) and the Railway deploy profile"
tags: [deploy, railway, server-mode, sleep, quiesce, idle, serverless, heartbeat, watchdog, session-pause]
related_paths:
  - "services/hub-rs/src/services/topology/idle_host.rs"
  - "services/hub-rs/src/services/topology/idle_host_tests.rs"
  - "services/hub-rs/src/services/sessions/mod.rs"
  - "services/hub-rs/src/server.rs"
  - "services/claudemon/src/session/store/lifecycle.rs"
  - "services/hub-rs/assets/web/m-next/js/bus.js"
  - "apps/native/src/wire/bus.rs"
  - "apps/native/src/ui.rs"
  - "deploy/railway/Dockerfile"
  - "deploy/railway/entrypoint.sh"
  - "railway.toml"
owner: Damien Touchette
last_reviewed: 2026-12-19
---

# Server mode and Railway

## Split

Everything behavioural is generic **server mode** in the hub; Railway is only
a deploy profile (`deploy/railway/`, `railway.toml`) that sets
`WKS_SERVER_MODE=1`, prepares the `/data` volume and seeds the host token.
The Fly deployment (images, runbooks, the Fly self-stop power provider) was
removed; the `nodes` registry's Fly wake for worker nodes remains.

## Hub

`serve --server-mode` / `WKS_SERVER_MODE` puts an `idle_host::Config` in
`Options::server_mode`; topology installs `IdleHost` beside quiescence. It
reuses `quiescence::evaluate` with an infinite client-idle window (any
interactive client attached blocks), and maps blockers to ACTIVE /
WAITING_ON_USER (only pending-approval/question) / IDLE. `peer-unreachable`
never blocks. Unknown evidence is ACTIVE, never idle.

Tunables are live settings: `server:` in config.yaml, `WKS_*` env overrides,
invalid values fall back with a warning (never a crash). The same settings cap
`sessions.idleShutdownMinutes` (`capped_idle_shutdown`): server mode can only
make per-session pausing sooner, and turns it on even when config says 0.

Quiesce: `EmbeddedClient::quiesce_sessions(include_waiting)` (claudemon's idle
fence with zero age; Paused, `stop_reason: idle`). If `held_sessions()`
(live inputs or PTY wrappers) is non-empty, or a fresh sample isn't sleepable,
or an inbound request bumped the `wakes` epoch, it postpones (another grace
period; `lastPostponed` on the status page) WITHOUT reaping. Otherwise a /proc
reaper (TERM then KILL anything named `claude` or running the Claude Code npm
package), then `idle-host.json` on the data dir. It never disconnects clients:
a connected client already blocks quiesce, so the only clients it could hit are
ones arriving mid-quiesce, and `disconnect_for_machine_stop` would tell those
the machine was stopped (4001, machinePaused).
An inbound HTTP request (except `/health` and `/debug/quiesce-status`) wakes a
quiesced host; work starting without one (a job) wakes it too.

The hello frame carries `sleepsWhenIdle`, and so does `/health`, so clients can
tell a sleeping host from a broken one.

The reaper kills only the hub's own descendants unless `WKS_DEDICATED_HOST`
(set by the Railway image) says the machine is the hub's alone. Never run a test
or a scratch hub with it: it kills every `claude` of that user, a developer's
own sessions included.

A job with a next run keeps the host ACTIVE (`Tunables::keep_jobs_awake`,
blocker `job-scheduled`), shell jobs included: nothing external wakes a sleeping
host for it. The hub's own services must connect with `Client::connect_service`,
never `Client::connect`: an ordinary connection counts as an attached client and
keeps the host awake for good (the library watcher did).
`tests/backend_owner.rs` runs a whole idle host to `QUIESCED`.

## Clients

m-next: on hello `sleepsWhenIdle`, a page hidden 30 s detaches (no dialling
while hidden); a failed dial reads "Waking remote host…" for 90 s.
Native: `Client::set_detached`; the window inactive for 5 min sends
`Command::Away(true)`; activation re-attaches. HTTP 502-504 on the handshake
(or a timeout to a known sleeping host) is a `WAKING` reason with a 3 s
backoff cap.

## Gotchas

- Replies are outbound packets: any scheduled poller (uptime monitor) keeps
  Railway awake, even of `/health`.
- Federation peers and nodes files hold sockets; don't configure them on a
  sleeping host. The watchdog (`watchdogSeconds`) logs socket owners.
- Only `stops_when_idle` adapters (Claude stream, Codex) are paused by the
  session sweep; an open PTY session keeps the host awake (held).
- Railway's builder rejects `--mount=type=cache` ids not prefixed with the
  service id, so the Dockerfile has none.
- The entrypoint does root work only on `/data` itself (and a first-boot
  `chown -R -P`); everything below is created as uid 10001 via
  `--prepare-volume`, so an agent's symlink can't steer a root write.
