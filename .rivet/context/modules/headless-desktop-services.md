---
title: Shared desktop services in the Rust backend
tags: [headless, desktop-host, services, parity, authentication, rust]
related_paths:
  - "contracts/desktop-service-methods.json"
  - "services/hub-rs/src/backend.rs"
  - "services/hub-rs/src/services/mod.rs"
  - "services/hub-rs/src/services/shell/mod.rs"
  - "services/hub-rs/src/services/topology/host_chores.rs"
  - "services/hub-rs/src/services/usage/keep_warm.rs"
  - "services/hub-rs/src/services/workspace/worktrees/artifact_cleanup_scheduler.rs"
  - "services/hub-rs/COMPANION_RETIREMENT.md"
owner: Damien Touchette
last_reviewed: 2026-11-14
---

# Shared desktop services in the Rust backend

## Current owners

`services/hub-rs` supplies the standalone service and the backend embedded by the
native client. Its owned Rust services replace the private Node companion. No
`desktop-host.cjs`, private stdio host bridge, `build:desktop-host`, or
`test:desktop-host` command is required by the current product.

The native app (the standard client) and `workspacer serve` both install the
Rust owners. The Electron app is deprecated (final release v0.170.0) but its
code (`nativeDesktopServices.ts`, the public dispatcher in
`main/headless/desktopHost.ts` and their shared JavaScript services) was deleted
with the Electron app. See [the companion retirement map](../../../services/hub-rs/COMPANION_RETIREMENT.md)
for the exact boundary.

Enabled plugin sidecars and provider CLIs remain external programs. In particular,
`plugins/examples/headroom` is a public trusted Node sidecar, not a replacement
private backend process. Node also remains desktop/build/test tooling.

## Host chores and notifications

Keep-warm (`claude.keepWarm`) and worktree artifact cleanup
(`agents.artifactCleanup`) were Electron main-process timers. They are now
Rust: `services/hub-rs/src/services/topology/host_chores.rs` starts both from
`Backend::initialize` once the engine and hub are ready, and stops them first
in `Backend::shutdown`. Only a backend that owns its engine runs them, so they
run under the native app's `--local` mode and `workspacer serve`, and not in a
native app attached to someone else's hub. Both read `config.yaml` each pass.
Without a configuration directory neither starts.

Keeping the computer awake (`agents.keepAwake`, off unless `true`) is
`services/topology/keep_awake/`: every 10 seconds the engine's own rows, the
running job commands, the scripts in the work queue and the launches being prepared decide whether to hold a
sleep lock, let go 60 seconds after the last work. It starts with Topology, as
it needs the jobs, and only with an engine. What it does not count, on purpose:
a session waiting on a card, a turn with `quiet_since` over 30 minutes ago, a
Codex turn with more than 30 minutes of rest left, a session whose row did not
change for 4 hours (a hanging command: `quiet_since` is never set for one), a
background task over 4 hours old (a forgotten dev server reads like a build), a
linked machine's sessions, a mode of `unknown` (a terminal keeps it forever).

On Linux the lock is `systemd-inhibit --what=sleep`, **never `idle`**: hypridle
(Omarchy) and the desktops stop their screen lock too on an `idle` lock. Since
systemd 257 a `block` lock also binds the user who took it, so their own
`systemctl suspend` is refused (before 257 it is not, so the lock does little); `block-weak` would let hypridle's through too.
logind ignores sleep locks for the lid (`LidSwitchIgnoreInhibited=yes`). The
lock ends with the hub, however that dies: the helper is `cat` on a pipe.
`server.keepAwakeWhileWaiting` is something else: a cloud host's traffic.

When no host has registered `notifications.post`, the Rust services install a
handler that validates the documented fields and publishes them as a
`notifications.posted` event (`notification_event` in `services/shell/mod.rs`), the topic
jobs already use. Attached clients decide how to show it; the native app shows
a notice and, in the background, an OS notification. With no client attached
the notification is only logged.

## Registry and authority

`contracts/desktop-service-methods.json` is the shared declaration; Rust reads it
for its owner-method gates (`services/hub-rs/src/auth.rs`). The TypeScript
registry generator went with the Electron app. Declaration membership is
not proof a runtime handler was installed: retain actual service inventory and
call/refusal tests.

Public `desktop.*` methods require authenticated host provenance at the bus
boundary; a scoped operator bearer alone does not acquire it. The manifest's
owner methods and `ui.asset` have distinct gates. Preserve those
boundaries when adding a method to native services, Rust services and the
renderer bus adapter in `renderer/src/backend/desktopServices.ts`.

Host snapshots, observed context, launch attribution and caller identity must
come from their actual owners, not browser-supplied fields. Rust's local lookup,
launch coordinator, session facade and workflow observers supply those facts.

## Launch and replacement ownership

The old Node `internal.prepareIntegration` callback maps to
`services/hub-rs/src/plugins/launch.rs`: an opaque permit belongs to a pending
owner launch, is rechecked after asynchronous plugin preparation, and cannot be
forged by a JSON grant. The plugin gets minimal context, not the host's credential
bearing environment. Generation-scoped lifecycle cleanup retains failed
revocations for retry.

The old private `replacement.*` callbacks and the Rust `ReplacementService` /
`NativeHost` that replaced them are gone: manager replacement was an Electron
board feature and was dropped with it. The journal remains for lineage, fences
and held messages, and `ReplacementState::settle_abandoned` closes any handoff
an older build left open at startup. Do not recreate the callback strings as
public RPCs.
Caller cancellation or lost acknowledgement is not proof a mutation was rolled
back and is not authorization to replay it. The spawn coordinator retains
accepted work beyond its caller, and actual engine observations fence teardown.

## Search in a project's files

`search.project` (`workspace/search.rs`) runs ripgrep's libraries (`ignore`,
`grep-*`) in the hub, so no `rg` has to be installed. The broker lets a local
handler run to its end when its caller cancels, disconnects or times out,
because a write must; only the reads in `STOPS_WITH_ITS_CALL`
(`runtime/broker.rs`), so far this one, are aborted. That stops a search at the
next file, read or match. Nothing can stop a pattern inside one line, so lines
(2 MiB) and patterns are bounded, and after 15 seconds the call answers with
what it has, `truncated` and `timedOut`, while the search keeps its permit
until its last thread ends. A file with a longer line, or that cannot be read,
is searched up to there and counted in `skipped`. A match's
`column` counts bytes in the untrimmed line and `text` is cut at 300
characters, so neither can place the match in the text shown: ask for
`preview`, whose `start`/`end` are characters of the cut it returns. `.git` is
skipped by the walk itself, never left to ignore rules, which a project file
can override. Hidden and ignored files, and matching capitals regardless of
the query's, are opt-in (`includeHidden`, `includeIgnored`, `ignoreCase`), so
agents' `search_project` keeps ripgrep's defaults.

## Files by name (`search.files`)

`services/workspace/file_search.rs` keeps each folder's list in memory and matches
there, so a client may ask on every pause in typing. The walk is the `ignore`
crate, with no `rg` or Git needed: Git's own rules in a repository, `.gitignore`
plus a short list of generated folders elsewhere. It stops at a file count and a
time and then answers `truncated`. A query with no hit on an old list walks again
before it says so.
A disk that never answers (a dead network mount) keeps the
thread that asked it, so each such folder gets one thread, not one per key typed,
and gives its walk's turn back.

What the composer inserts was tried against Claude Code 2.1: `@path` is attached
only when it starts a word, and needs `@"…"` when the path has a space or does
not end in an ASCII letter, digit or `_`.

## Persistence and retirement

Current configuration has a Rust writer and, in the deprecated Electron app, a
TypeScript writer. The Rust runtime
owns its launch/replacement journals and standalone analytics store; it does not
silently convert all Electron history. `PERSISTED_STATE_REVIEW.md` distinguishes
per-family byte/reopen/failure evidence. Retired intent-workspace SQLite/artifact
preservation is tested across two real Backend lifetimes; preserving old user
data is separate from restoring the retired feature.

Original Go source, where retained, is a reference only. Historical private-pipe
framing, Node discovery and bundle commands are documented in Git history and
source-specific migration reviews. For deliberate oracle execution use the
pinned-checkout commands in [scripts/reference/README.md](../../../scripts/reference/README.md).
There is no automatic fallback to a current-tree Go service or private companion.

## Validation

From the repository root, `make check-hub-rust-assets` checks portable generators
and retained assets, and `make test-hub-rust` exercises the shared backend.

Relevant actual tests include launch lifecycle/spawn, plugin preparation,
manager lineage settlement, workflow/task ownership, legacy preservation,
and headless capability completeness. Browser dispatch fixtures use the actual
Rust broker with explicit test-support setup; mocked service tests alone do not
prove process ownership. Electron packaged, native installer and platform gate
receipts remain separate. This context does not mark any migration gate verified.
