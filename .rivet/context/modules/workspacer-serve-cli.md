---
title: workspacer serve CLI (headless server launcher)
tags: [hub, cli, headless-server, process-supervision, auth-token, remote, ports]
related_paths:
  - "services/hub-rs/src/cli/mod.rs"
  - "services/hub-rs/src/cli/serve.rs"
  - "services/hub-rs/src/cli/parent.rs"
  - "services/hub-rs/src/cli/identity.rs"
  - "services/hub-rs/src/cli/admin.rs"
  - "services/hub-rs/src/cli/install.rs"
  - "services/hub-rs/src/cli/agents.rs"
  - "services/hub-rs/src/cli/background.rs"
  - "services/hub-rs/src/cli/target.rs"
  - "services/hub-rs/src/cli/watch.rs"
  - "services/hub-rs/src/cli/mcp.rs"
  - "services/hub-rs/src/cli/mcp_install.rs"
  - "docs/agents-as-tools.md"
  - "docs/background-agents-cli.md"
  - "services/hub-rs/src/backend.rs"
  - "services/hub-rs/CLI_MIGRATION.md"
owner: Damien Touchette
last_reviewed: 2026-09-30
---

# Workspacer headless launcher CLI

## Commands and ownership

`services/hub-rs/src/cli/mod.rs` dispatches serve, plugin dev, status,
token, jobs, fleet, install-cli and help. The installed command is `workspacer`;
its shipped executable is `workspacer-rust`.

Full `serve` owns the session engine, bus, shared desktop services and optional MCP
facade in one Rust process. It does not launch separate hub, brain, MCP or private
Node companion executables. Legacy child-binary override flags fail explicitly.
Electron has a separate topology: it owns its daemon and registers its desktop
capabilities with a control plane that it either owns or adopts.

## Planning and startup

Put serve-specific flags after the subcommand, for example
`workspacer serve --data-dir /absolute/state`. The planner validates roles, ports,
paths and identity before startup. Changing either daemon port in full mode
requires an explicit `--claudemon-db-path`. Explicit database paths win; otherwise
absolute XDG data or the selected home supplies the default. An alternate port
never silently selects a shared default database.

`--hub-only` starts the control plane without owning an engine. Optional
`--external-claudemon[=URL]` requires explicit hub-only mode and validates the
borrowed daemon's maintenance health identity before starting. A bare flag uses
the configured loopback API port. This integration does not own the borrowed
process, hooks, database or lifetime. A control plane can also start without a
borrowed daemon; external capability providers may register later.

Full mode strips claudemon hook entries an earlier version merged into
`~/.claude/settings.json` and every configured Claude profile's settings
(`profiles::claude_settings_files`) unless `--no-claudemon-init` is selected,
which also stops a launch from cleaning its own profile's file. Each file has a
thread of its own that neither readiness nor shutdown waits for, so a dead mount
fails nothing. Failure warns and continues. Nothing is
written into those files any more: normal sessions use no hooks, and terminal
(PTY) launches carry theirs per launch through `--settings` (see `claudemon-http-api`).
The owned engine binds loopback; `--host` selects the hub listener. Startup errors
clean up the owned graph. The readiness check verifies MCP service identity,
Rust implementation, listener, expected hub and initial catalog readiness.

Ready output includes endpoints and a pairing credential. JSON mode keeps the
banner structured; `--quiet` suppresses both banner formats. Avoid treating a
ready banner as proof that every later external provider has registered.

## Shutdown and ownership

Interrupt or Unix SIGTERM initiates owned backend shutdown. A second signal may
force exit. With `WORKSPACER_PARENT_PID` set, the launcher also watches the declared
parent and stdin EOF; ordinary foreground stdin EOF without that opt-in is not a
shutdown request. Unexpected backend failure/stoppage produces an error.

There is no legacy sibling-process restart loop in this launcher. Plugin sidecar
supervision has a separate owner; see [process supervision](hub-process-supervision.md).
A borrowed daemon remains alive when the CLI exits. Similarly, quitting Electron
must preserve an adopted hub while removing Electron's registered capabilities;
the surviving hub's tool catalog should reflect its remaining providers.

## Agent commands and the background hub

`run`, `ps`, `logs`, `send`, `wait`, `approve`, `deny`, `answer` and `stop` are bus
clients; the design and the exit codes are in `docs/background-agents-cli.md`.
Things that are easy to break:

- Anything written to the config folder beside a missing `remote-token` reads as
  STATE LOSS. `serve --detach` therefore creates the identity first, and passes the
  hidden `--new-install` so the child's config store does not warn either.
- The start banner holds the pairing credential, so the background child's stdout
  goes to null and only stderr is logged.
- `background-hub.json` counts only while `background-hub.lock` is held.
- Unknown `launch.spawn` keys pass through an older hub, so `run --worktree` also
  checks the receipt. A new spawn key needs entries in both
  `contracts/spawn-parameter-*.json` and the counts in
  `tools/capability-source-check`.
- `cli/compat.rs` scopes flags to the subcommand: `-f` takes a value in `jobs add`
  and none in `logs`.
- A driver error in a transcript is an `assistant_text` with no `message_id`; that is
  how `wait` tells a failed turn from a reply.

## Agents as tools (`workspacer mcp`)

A face on `agents::launch`, `agents::message` and `watch::Turn` for a Claude Code or
Codex outside Workspacer; see `docs/agents-as-tools.md`. Easy to break:

- Its stdout is the protocol: nothing it calls may print there.
- Progress does not extend Codex's `tool_timeout_sec` (300 s by default in 0.180) or
  Claude Code's `MCP_TOOL_TIMEOUT`, only Claude Code's limit on silence.
- The server's name must not be `workspacer`. The engine gives Codex
  `-c mcp_servers.workspacer.url=…`, and Codex refuses to start when the user's config
  has a stdio server under that name ("url is not supported for stdio").
- Codex starts stdio servers with a scrubbed environment. Without `env_vars` naming
  `WORKSPACER_SESSION_ID`, one inside a session looks like one outside.
- `mcp install` lets each client write its own settings. `codex mcp add` cannot set
  `tool_timeout_sec` or `env_vars`, so Codex's goes through `codex app-server`'s
  `config/value/write`. `claude mcp add-json` does not replace: one
  that is there is removed and added again.

## Status and credentials

Every command finds its hub through `cli/target.rs`; none builds an address of its
own. `brain.info` carries `engineApi`, the loopback port of the hub's engine, which
`status` and `cleanup-agents` need because the app's engine port is random.

`status` probes claudemon and hub health, then uses **brain.info** to distinguish a
registered brain from a bus with no provider. The retired fs.cwd probe could
be answered by desktop and is not the current implementation. The brain line is
informative; the command’s success criteria for daemon/hub health must not be
mistaken for proof that every provider capability is present.

The host token is stored under the shared Workspacer config directory as
`remote-token`. A missing token amid other state is suspected identity loss
(`state_loss::CLIENT_FILES` lists what the app and the TUI keep there; add any new
client-side file to it, or it blocks the first `serve`):
serve refuses unless the credential is supplied or `--allow-new-token` explicitly
accepts a new identity. For serve a seeded `config.yaml` counts as that state
(a deployment bootstrap re-seeds it every boot, so a first identity there is
provisioned explicitly). Only the desktop's embedded backend (`wks-native`,
`load_or_create_desktop_host_token_after`) treats `config.yaml` and its lock
alone as a fresh folder and mints; it honors `WORKSPACER_ALLOW_NEW_TOKEN=1` as
its explicit escape, and the native window shows the refusal. Deleting the token is not ordinary recovery preserving
existing pairings. Scoped records live separately in tokens.json.

`token create/list/revoke` operate on those scoped records. Revocation accepts a
unique prefix of at least eight characters or the full token and refuses ambiguity.
The running bus periodically revalidates existing scoped connections; the CLI’s
older receipt text about already-open connections is not the current bus behavior.
Host-token rotation and plugin-token revocation are separate mechanisms.

`token facade-authority` changes identity-delegation authority on an exact unique
infrastructure label. It accepts a dedicated operator service token, not a session
or Remote Control pairing, and does not expose a self-granting bus method. This
is separate from ordinary method scope and from authenticated-host-only admin
rights. Inspect its validation before provisioning a facade’s outbound credential.

## The hub as a service

`workspacer service` (`cli/service/`, design in `docs/hub-service.md`) runs the
desktop app's own hub under systemd or launchd. Things that are easy to break:

- `desktop.rs` says which stores and ports that hub uses, for the app
  (`embedded/rust_local.rs`) and `service run` alike. Change it there, or the two
  drift and one opens state the other does not have.
- The unit file is the opt-in. The app looks for its own data folder in it, so the
  folder must be written as the app names it (canonicalized).
- `service run` announces itself like `serve --detach` does (`background.rs`), in
  the app's config folder: `background-hub.lock` is how the app, the TUI
  (`running_app.rs`) and the CLI (`target.rs`) tell a running service from a record
  a crash left.
- A stop request may say `keep-agents`. A signal cannot, so `systemctl restart`
  ends the agents and `service restart` does not. `restart` says the same and ends
  the hub with code 75, so the service manager starts it again by itself.
- The hub may come back on another port. The app asks for its address before each
  dial (`Config::locate`), and sends no token while the lock is free.
- `scripts/test-hub-service.sh` takes it through its life under the real service
  manager; `release.yml` runs it on the packaged programs.

## Jobs, fleet, and installation

`jobs` is the owner-credential administration path for scheduled specs; see
[hub jobs](hub-jobs.md). `fleet quiescence` reports the hub’s fleet-rest verdict
with an exit-code contract for scripts. Plugin dev builds on the common launch
flags and adds its reload workflow; it is not a separate set of daemon defaults.

`install-cli` symlinks on Unix or copies on Windows and avoids copying over itself.
Binary discovery follows the actual target after symlink resolution. It does not
install every external provider CLI, sign in accounts, or provision a cloud node.

The core standalone runtime does not require Node or `desktop-host.cjs`.
Optional plugin sidecars and external provider CLIs can have independent runtime
requirements. Electron still supplies its public JavaScript services; those are
not the retired private companion.

## Verification

`services/hub-rs/CLI_MIGRATION.md` maps retained launcher behavior and intentional
ownership changes to production files and tests. Rust `tests/cli.rs`,
`tests/backend_owner.rs`, `tests/backend_hooks.rs` and `tests/shutdown.rs` exercise
planning, real temporary-state startup, identity, borrowed ownership and shutdown.

Packaged service and Electron ownership smokes supply separate artifact evidence.
Do not infer cross-platform execution from Linux results, or installed GUI
behavior from a backend harness. The cutover ledger and exact CI/release receipts
remain the authority for completed gates; this source review does not certify them.
See [server mode and Railway](server-mode-railway.md) for the cloud host image and `--server-mode`.
