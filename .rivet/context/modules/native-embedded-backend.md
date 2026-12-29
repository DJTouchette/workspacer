---
title: Native embedded backend lifetime and hub integration
tags: [native, gpui, claudemon, embedded, tokio, channels, hub, shutdown]
related_paths:
  - "apps/native/src/embedded/mod.rs"
  - "apps/native/src/embedded/rust_local.rs"
  - "apps/native/src/wire/backend.rs"
  - "apps/native/src/controller.rs"
  - "services/claudemon/src/daemon/embedded.rs"
  - "services/hub-rs/src/backend.rs"
last_reviewed: 2026-09-29
---

# Native embedded backend

`EmbeddedBackend` (`embedded::EmbeddedBackend`, formerly `NativeHost`) starts an owned OS thread and Tokio runtime without entering a
runtime on GPUI's thread. The UI sends bounded typed controller commands and
receives the latest immutable view through Tokio watch. Keeping the `EmbeddedBackend` alive
keeps the controller loop alive without a window; dropping a UI receiver is not shutdown.

Existing-hub and demo modes remain independent from local embedding. Explicit
`--local` or `--rust-local-dir` selects the shared Rust `Backend` (the `rust-hub`
feature is required). The default directory is `Workspacer Native` in the
platform local-data directory; a folder left by a preview build
(`Workspacer Native Rust Preview`) is renamed to it on first launch when that
is safe (`apps/native/src/shell/data_dir.rs`), and one app runs per data folder
(`apps/native/src/shell/instance.rs`). An override directory owns its own config, hub data and
SQLite file. Old service-bundle/database overrides and custom hub/MCP ports are
refused. Bare GUI startup still attaches to an existing hub.

With `workspacer service` set up, `--local` does not start that backend: it is
`Mode::Service`, which starts the service if needed and connects to it as the
owner (`rust_local::service`). It keeps this install's settings scope, data-folder
claim and update trial; only `--rust-local-dir` never uses the service.

The local owner prepares claudemon and initializes the Rust hub/services/MCP
inside the application, then connects `Backend::in_process` to its handle. It
starts no Go gateway, brain or private Node companion. Claudemon retains owned
loopback API/hook listeners on assigned ports for external integrations; owned
listener receipts support shutdown checks. The same shared Rust backend can run
under the standalone `workspacer-rust serve` CLI. CLI signal/stdin/parent watching
is separate from library lifetime and never imposed on the GUI.

Local readiness follows successful initialization and in-process connection,
with a 90-second startup budget. Controller completion, requested shutdown or
backend failure all join the shared owner's cleanup. An unrelated responsive
listener is never adopted as the local owner's engine. Local provider accounts
and configured manual Claude hook integration still use the selected home;
isolated backend stores do not mean every external integration is isolated.

The controller loop ends when its event stream does, and its owner then shuts
the hub and the agents down. So `forward_embedded` (`wire/backend.rs`) ends that
stream only when the hub has stopped. A view that falls behind gets
`Event::Missed` over the same connection: events are held to fixed numbers (64 in
the hub, 256 in the client, 256 for the controller), and the controller reads
everything events keep current again (`resync_missed`), once a second at most and
always after the last loss. A document newly followed by events belongs in that
resync. If the hub closes the in-process connection, it is replaced.

The claudemon library has its own named thread/runtime, readiness/status watch,
bounded command/reply API and exclusive store/listener ownership. UI commands
travel through the controller off GPUI's thread. External clients may still use
the supported HTTP/WebSocket interfaces; embedding removes private backend
process hops, not every network interface or third-party provider process.

The app and both hub binaries run the engine on glibc's allocator on Linux, so
their `main` calls `claudemon::memory::keep_trimmed`. It fixes glibc's trim
threshold at 1 MB, since `malloc_trim` never releases the free end of a
thread's arena and glibc otherwise keeps up to 64 MB there. It also starts a
thread that runs `malloc_trim` after the engine calls `memory::release_soon` (a log forgotten, a
large transcript read) or once the process goes idle. A trim holds an arena's
lock, which the UI thread may want, so nothing else should call it. Limiting
the arenas was measured and left out: it slows many streaming agents. The
standalone `claudemon` uses mimalloc and none of this.

The embedded engine uses explicit shutdown rather than installing process
signal handlers or Windows job confinement for the host UI process. Spawn
admission and PTY reaping are fenced during shutdown. If runtime cleanup times
out, the process must not start a replacement engine over potentially surviving
work. Agent process crash survival is not guaranteed by using another thread.

Window close quits by default; `--keep-running` minimizes the existing window
so the taskbar/dock can restore it. Explicit Quit remains the shutdown action. GPUI quit observers synchronously
join the backend before returning their ready future: macOS termination need
not return from Application::run, and GPUI allows only 100ms for async quit work.
Native launches and resumes use stream transport, also for a session that ran
in a terminal. The local owner (unless `--no-claude-hooks`) strips legacy
claudemon entries from the settings of every configured Claude profile at
startup, without waiting for it, and a launch strips its own profile's file
first; it never adds any. Stream sessions use no hooks; terminal ones get
theirs per launch, whatever that flag says.

Use the native UI/protocol suite, claudemon lifecycle tests and shared Rust
backend/launcher tests for changes here. The native harness Rust embedded probe
uses the actual shared backend with isolated state and no model calls, checking
readiness and owned-listener release. This is a headless backend probe, not proof
that the installed GPUI window rendered or a perceived-latency benchmark. The
Windows release smoke checks package install/upgrade/uninstall plus that probe.
Witness leaves some embedded sources unmapped; co-change test selection alone
is not lifecycle coverage. Performance changes need a named reproducible
workload and explicit separation between parser/controller timings and actual
window rendering.

## One connection per chat

`Controller::beside(session)` (`apps/native/src/controller/beside.rs`) opens another
connection to the same hub for a chat beside the window's first. The window's controller
loop starts it (`Backend::another`), so it works the same with the hub in process, as a
service or remote. What only the window's connection does is in that file's table:
`ui.*` requests, polling usage and installed CLIs (the others copy them), jobs, and the
model alias names, which are one table per process. A chat's connection never picks
another session when its own is not listed. Away and the reconnect after a power pause
reach every chat: one socket left open would keep a sleep-on-idle host awake.

## Chats side by side

On by `Settings.side_by_side` (Settings → General). What is kept is
`apps/native/src/shell/splits.rs`: per hub a list of splits (up to three chats, their
shares of the room, the one in use), in `native-splits.json` beside the settings.
`ui/conversation/split.rs` draws the open one:

- The window's own `Workspace` shows one of the chats (`SplitUi::home`) inside its main
  view. Every other chat is a side-chat `Workspace` with its own connection, drawn by the
  window over the slot kept for it. No chat moves between workspaces.
- A chat that leaves the screen *rests*: it gives its text to the store (`ui/sessions/
  unsent.rs`), stops writing there, and is dropped once nothing it sent, launched, uploaded
  or has unsaved in its editor is left (`at_rest`). Another chat may show its session then.
- `ui/sessions/split_rows.rs` is the sidebar's section for them, above the sessions, which
  keep their own rows. `on_screen_as` says which sessions the list marks: the chat in use,
  and more quietly those beside it.
- `Workspace::on_screen` is what counts as looking at a session (finished-turn marks).
- To show a session, use `go_to_session`: its chat when that is on screen, else it opens by
  itself. `Command::Select` through `Workspace::command` always leaves the split;
  `select_session` never does.
- What acts on "this chat" from the window (the switcher's commands, the keyboard after a
  dialog) goes through `with_chat_in_use`; `session_in_use` is the session it is on.
- One place beside the chats takes a file, a browser or background tasks
  (`conversation/side_panel.rs`): the chat's that opened something last, whatever chat is
  in use. A side chat's panel is drawn in the window by its `SidePanel` view. When the
  editor there asks about unsaved edits, the newcomer opens over its own chat (`over_chat`).
- A page about a side chat's session (`Screen::of_session`) covers the split
  (`SplitUi::page`) until it is closed or another chat is used.
- An archived chat leaves its splits, here or by another device, and goes back when that is
  undone (`settle_archived`, `SplitUi::taken`); a deleted one leaves for good. Opened though
  it is archived, it stays until it is closed or the app restarts: that is not saved.
- To see one: `native-harness serve --rich-transcript --sidebar-mix --sessions 6`, then
  `scripts/smoke.py --bus ... --no-input --split demo-0000 demo-0002`.

A chat in its own window (`ui/conversation/chat_window.rs`) is such a chat too, one that
no split holds: `SideChat.window` has its window, and the main window's workspace owns it.

- A session is in one place: going to it raises its window, opening it beside another or
  bringing it back closes that window.
- What it asks of the main window goes by `ask_window` (the main window comes forward) or
  `tell_window` (it stays where it is). Its own window is `main_window` to it.
- Closing it waits for unsaved edits and for what it is sending. Closing the main window
  asks about the edits of every chat, then closes them all.
