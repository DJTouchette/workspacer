# Workspacer remote host on Railway

One Railway service runs the Rust backend (hub + embedded claudemon engine) and
the agents it launches. Clients connect over HTTPS: the native app as a remote
host, or a browser/phone through the hub's `/m-next/` page. The service sleeps when
nothing is happening and wakes on the next request.

Almost all of this is generic **server mode** in the hub
(`services/hub-rs/src/services/topology/idle_host.rs`). The Railway-specific
part is this folder plus `railway.toml` at the repo root, and all it does is
build the image, prepare the volume and set `WKS_SERVER_MODE=1`
and `WKS_DEDICATED_HOST=1`. With the second, going to sleep stops every `claude`
process in the container; without it, only those the hub started. Don't set it
on a machine you use yourself.

## How the sleep works

Railway Serverless sleeps a service after about 10 minutes with **no outbound
packets**. Inbound traffic does not count, and the next inbound request wakes
it (a cold start). So the host controls sleep by controlling its own traffic:

| Phase | When | What the host does |
|---|---|---|
| `ACTIVE` | an agent is mid-turn, a client is attached, a job is running or has a next run | nothing extra; agents make their own traffic |
| `WAITING_ON_USER` | only a permission prompt or question is outstanding | heartbeat every 3.5 min if `keepAwakeWhileWaiting`, else treated as idle |
| `IDLE` | nothing outstanding for `idleGraceSeconds` | quiesce |
| `QUIESCED` | after quiesce | sends nothing until an inbound request |

**Scheduled jobs keep the host awake.** Nothing outside wakes a sleeping host
when a job's time comes, so a job with a next run, however far off, would be
missed. While one exists the host stays `ACTIVE` and the status page lists it as
a `job-scheduled` blocker. To let the host sleep, turn its schedule off or run
that job on a machine that is always on.

**Quiesce** pauses every quiet session (its `claude` process stops and the
session reads *Paused*). If any session could not be paused (mid-turn,
engine-bound, or with a terminal attached) the host stays awake and tries again
after another grace period. Otherwise it SIGTERMs and then SIGKILLs any stray
`claude` process left over, writes `idle-host.json` to the volume and logs
`quiesced at <ts>`. A request that arrives during a quiesce cancels it. A paused session resumes the same conversation from its
transcript on its next message. That stays true across the cold stop, because
the session database and `~/.claude` are on the volume.

Server mode also pauses each quiet session after `sessionIdleMinutes`
(default 5) **while the box stays awake**. Idle `claude` processes are most of
what an awake-but-idle host costs.

Resuming a session loses: a pending approval (it's asked again), background
shells or dev servers the agent started, and the warm prompt cache (the first
resumed turn re-reads context). PTY/terminal sessions are never paused, so an open
terminal session keeps the box awake; close it to let the box sleep.

Two things also keep it awake, and the watchdog names their sockets: a
connected federation peer, and the opt-in usage keep-warm turn.

## Settings

Server mode tunables live under `server:` in the hub's `config.yaml`, read live.
A `WKS_*` Railway variable overrides each one.

| `config.yaml` | Variable | Default |
|---|---|---|
| `server.keepAwakeWhileWaiting` | `WKS_KEEP_AWAKE_WHILE_WAITING` | `false` |
| `server.idleGraceSeconds` | `WKS_IDLE_GRACE_SECONDS` | `120` (min 10) |
| `server.sessionIdleMinutes` | `WKS_SESSION_IDLE_MINUTES` | `5` (0 = off) |
| `server.heartbeatSeconds` | `WKS_HEARTBEAT_SECONDS` | `210` (min 30) |
| `server.heartbeatUrl` | `WKS_HEARTBEAT_URL` | `https://www.gstatic.com/generate_204` |
| `server.watchdogSeconds` | `WKS_QUIESCE_WATCHDOG_SECONDS` | `900` (min 60) |

`sessions.idleShutdownMinutes` still applies, but in server mode it can only
make the per-session pause **sooner**. An invalid value keeps its default and
shows up in `settings.warnings` on the status page.

## Setup

1. **Create the service** from this GitHub repo. Railway picks up
   `railway.toml` (Dockerfile build, `/health` check, Serverless on). In
   *Settings → Deploy*, check that **Serverless** is on. Leave
   `deploymentStop` alone, because a stopped deployment does not wake on
   requests.
2. **Add a volume mounted at `/data`.** The entrypoint refuses to start without
   one (`WKS_ALLOW_EPHEMERAL=1` overrides that, for testing only). Everything that
   must survive a sleep is on it: `HOME=/data/home` (with `~/.claude` and
   credentials), `/data/repos`, hub state and the session database.
3. **Set `WKS_HUB_TOKEN`** to a long random string (`openssl rand -base64 36`).
   It seeds the host token on the volume on first boot. Every route that reads
   or acts on the host requires it or a token paired from it; only the bare
   `/health`, the static `/m-next/`, `/m` and `/remote` page shells and the rate-limited
   pairing endpoint answer without one. To rotate it, delete
   `/data/home/.config/workspacer/remote-token` and redeploy with a new value.
   Agents run as the same user as the backend, so an agent can read that
   file: treat anything the agents can do as something the token holder can
   do, and the reverse.
4. **Generate a public domain** (*Settings → Networking*). The entrypoint trusts
   `RAILWAY_PUBLIC_DOMAIN` for browser origins. Set `HUB_TRUSTED_HOSTS` for a
   custom domain.
5. **Turn auto-deploy off** for this service (*Settings → Source*), or accept
   that a push restarts the container. A redeploy gets SIGTERM, then
   `drainingSeconds` (60), then SIGKILL. In-flight turns are cut, and sessions
   come back resumable.
6. **Sign in once.** Open a terminal from a client on the host and run `claude`,
   then `/login`; the credentials land in `/data/home/.claude`. For git, run
   `gh auth login` (or put a credential helper or SSH key under
   `/data/home`). Never bake credentials into the image. If you'd rather not do
   the interactive login, a `CLAUDE_CODE_OAUTH_TOKEN` variable (from
   `claude setup-token`) also works.

Connect the native app to `https://<domain>` with the token, or open
`https://<domain>/m-next/` on a phone.

## Checking it

`GET /debug/quiesce-status` (operator token as a Bearer header) shows the
phase, live settings, blockers, the last quiesce, what a cold start restored
from, and every socket with its owning process:

```sh
curl -s -H "Authorization: Bearer $TOKEN" https://<domain>/debug/quiesce-status | jq
```

Neither `/health` nor this page wakes a quiesced host or resets its idle timer.
Their **replies** are outbound packets, though, so don't poll either one on a
schedule: an uptime monitor would keep Railway from ever sleeping the box.
Railway's own health check runs only during a deploy.

If the host has been `QUIESCED` for `watchdogSeconds` and is still running,
something is still sending. The watchdog logs the outbound sockets with their
PIDs (`server-mode: WATCHDOG ...`), and the status page keeps the report. Trust
that over Railway's network graph, which only shows public traffic.

The image disables nonessential traffic for Claude Code
(`CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`,
`CLAUDE_CODE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL`; this also turns off
Remote Control and other flag-gated features) and the toolchains' telemetry.
Don't configure federation peers or a nodes file on this host: those links
keep sockets open.

## Acceptance checklist

1. Start a task, close the client. The box stays up until the turn ends, then
   `quiesced at` is logged within about 2 minutes and Railway sleeps it within about 12.
2. No clients, no agents: it sleeps within about 12 minutes (dashboard shows *Sleeping*).
3. Open a client while it sleeps: the client shows "waking remote host...",
   rides out the 502s, and earlier sessions are listed as Paused and resume.
4. Leave an agent at a permission prompt. With `keepAwakeWhileWaiting=true` it stays
   up past 10 minutes; with `false` the box sleeps and the session resumes after.
5. Once quiesced, `/debug/quiesce-status` shows `sockets.outboundCount: 0`.
6. `dotnet new console -o /data/repos/hello && dotnet build /data/repos/hello` works.

## Image

`deploy/railway/Dockerfile` (build context: repo root): Debian trixie with
Node 22, git, gh, build-essential, Go (latest stable at build, or `GO_VERSION`),
the .NET SDK (`DOTNET_CHANNEL`, default 10.0), Bun, Claude Code
(`CLAUDE_CODE_VERSION`), and `workspacer-rust` + `claudemon` built from source.
It builds for the builder's architecture; arm64 works. Toolchains sit under
`/usr/local`, `/usr/share/dotnet` and `/opt`, outside the volume.

## Cost (estimates; measure a week of real RAM and CPU)

Railway bills $10/GB-month of RAM, $20/vCPU-month and $0.15/GB-month of volume
on actual use. The Hobby plan has a $5 minimum that includes $5 of usage.

- About 8 h/day on weekdays: roughly $15/month. About 12 h/day: roughly $27/month.
- Never sleeps but quiesced (backend alone, about 200 MB): about $5/month.
- Never sleeps with 5 idle `claude` processes: about $21/month. Server mode's
  session pause and quiesce exist to avoid this.
