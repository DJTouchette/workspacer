---
title: wks-tui: bus-first terminal client with claudemon direct mode
tags: [tui, rust, claudemon-client, sse, vim, overlay]
related_paths:
  - "apps/tui/src/**/*.rs"
  - "apps/tui/Cargo.toml"
owner: Damien Touchette
last_reviewed: 2026-12-26
---

# Standalone wks-tui client

## Startup and connection ownership

`apps/tui` is the standalone ratatui client, separate from embedded
`claudemon watch`. `main.rs` selects bus mode by default; `--direct` bypasses
it, and so does `--claudemon-url` without a hub address. A CLI/environment bus
URL wins over `hubUrl` in `tui.json`; either one is a *given* address, also when
it equals the default. `daemons::bus_url` adds a missing `/bus` and turns
http(s) into ws(s). Token precedence is explicit CLI/environment, config, then
the local saved hub token. When none of those
names a hub, engine or token, `running_app.rs` first looks for the desktop app:
it keeps its token and ports in its own data folder (`config/remote-token`,
`config/running-ports.json`), not in `~/.config/workspacer`, which is
`workspacer serve`'s.

For a given hub address nothing is ever started, hub or engine, and there is no
fallback: the TUI keeps trying and shows why it cannot connect
(`_bus.disconnected` carries the reason, such as a refused token). Otherwise
`daemons.rs` starts `workspacer-rust serve` for a missing loopback bus. `--no-spawn` disables bootstrap. The Rust binary comes from an explicit
`WKS_RUST_BACKEND_BIN`, beside the TUI, the repository release directory or
PATH. The TUI passes its parent PID and holds the child's stdin open. Dropping
the owner closes stdin, waits up to five seconds, then kills/waits if necessary.
A pre-existing bus or daemon stays externally owned; an already-running daemon
prevents the TUI from starting a competing shared backend. No Go hub or brain
is launched.

Direct mode or a failed local Rust bootstrap may still start standalone
claudemon, only for a loopback address on port 7891 (hook port 7890). A hub that
answers has its own engine, on whichever port, so none is started beside it. The guard kills/waits only for
children it started. Port availability alone is not provider health proof.

An unusable default bus can cause startup fallback to direct claudemon. This is
a startup choice, not per-call silent failover. Executable bootstrap and the ownership distinction above are authoritative.

## Transports and state

`claudemon.rs` implements raw TCP HTTP/SSE with a fresh connection per ordinary
request. It is intended for the daemon's HTTP surface; stripping an HTTPS scheme
in its host parser does not add TLS. There is no ordinary-request timeout
wrapper. Event/statusline/conversation SSE loops reconnect with backoff from
500 ms to 8 seconds. PTY 404 becomes `NoPty` and falls back to transcript view;
transport disconnection is retriable. Do not treat every missing PTY as a daemon
failure.

With a hub, `Claudemon` holds the `BusClient` (`Claudemon::set_hub`) and every
read and terminal write of it goes over the bus; its own `base` address is not
used, and the engine's SSE feeds are not started. So a new method there needs both
routes. `App::connected` then follows the bus (`_bus.connected`/`_bus.disconnected`).

`bus.rs` contains the reconnecting WebSocket client and `Driver`. Local methods
use bus when a BusClient is configured, otherwise direct REST. A disconnected
configured bus returns failure; it does not automatically retry via REST.
Remote-owned drivers qualify methods and explicitly refuse local fallback.
Pending calls fail on a dropped connection. A returned error does not guarantee
the remote side effect was absent.

The local agent list has one reader (`apps/tui/src/app/roster.rs`): the hub's
`sessions.snapshots` (its live and sidebar sessions; `sessions.recent` is added when
stopped history is shown) or the engine's `/sessions`. An unstamped
`sessions.snapshot` event is a whole row and is folded in without a read
(`App::upsert_local`, `federation::local_agent`). The hub's row has both the
engine's snake_case keys and camelCase ones, some of them twice, so map it by hand:
deserializing it as `Agent` fails on the duplicates. A hub does not list plain
shells, so `fold_fleet` keeps shell tabs itself. Daemon events and changes of the
hub's open set go through `App::on_changed` and are read at most every 500 ms, one read at a time, with
a last read after the last change and retries when one fails or hangs. What the
user does and a (re)connect use `App::refresh` or `Roster::read`, which do not
wait. Never fetch the list beside the reader; federation has its own row adapter and remote store. Conversation
events are sent only to who subscribes to `sessions.conversation.<id>`, which
`load_transcript` does; the hub's `ready` frame says from where on it sends, and
the transcript is read again unless it stands just there
(`App::apply_bus_conversation`). `event_loop.rs` merges keys, daemon events/statuslines/conversation,
bus messages and PTY bytes into App reducers: everything queued is applied
together and drawn at most 30 times a second, but keys, resizes and terminal
output soon after a key (its echo) are drawn at once. Base64 PTY payloads from direct
SSE and bus topics decode independently into the same terminal emulator.

Reactions come with a conversation read and with the deltas, all of them each
time. `ConvFold` keeps where each message is by its `message_id` and draws them
under it; a change counts as a commit, so the transcript is drawn again.

## Alerts

`alerts.rs` decides which change of a row is news, with the same rules as native's
`attention_transition` plus the kernel's `delegated`; `App::alert_changes` runs it
in `fold_fleet` over the list before and after, so a row seen for the first time
(start, reconnect with an empty list) never alerts. It queues a `Ring` in
`App::rings`, which only `event_loop::run` hands to the terminal, after a draw:
nothing else may write to stdout while ratatui owns it. Whether the user is there
is `Presence`: the terminal's focus events, assumed focused until the first one,
or under tmux and screen (which pass none on by default) a key in the last minute. The
header shows `App::alerted` under any live toast, so an alert never hides an
error that is said once. Session names and questions are agent-written, so all text for an
escape sequence goes through `alerts::plain`.

## Search in chats

`app/search.rs` asks `sessions.search` (or the engine's `GET /search` without a
hub), then again with `linked: true` when the hub names linked machines. Enter
opens the chat at the message: `App::landing` holds the match until the
transcript reaches back to its `seq` (`read_back_to`), then the next draw looks
for its words in the lines as they are wrapped. A match in a session that is in
no list adds a row for it to `App::past`, kept while the app runs. A subagent's
chat gets a row of its own there, under the id `session\0agent` (`search::subagent`),
that is only read.

## Driving agents and federation

Keep each `Driver` verb, direct REST method and corresponding hub capability
consistent. Model switching uses the daemon's durable selection contract and
preserves queued/applied outcomes. Legacy PTY responses requiring slash commands
become upgrade-required errors; do not restore an untracked client-side `/model`
write. New Claude launches carry the TUI's configured transport explicitly.
Provider permission choices are launch configuration, not Workspacer tool grants.

The spawn form's worktree choice is `Driver::worktree`: it sends `worktree` with
`requireWorktree`, so the hub refuses rather than falling back to the project's
folder, and an older hub that fell back anyway has its agent stopped
(`Driver::got_worktree`), as the CLI does. The base is the hub's default.

`federation.rs` seeds/reseeds peer fleets, accepts sparse rows, preserves richer
fields and keeps offline tombstones. Live summaries exclude stopped backlog.
Remote model/message/signal operations qualify to the owner. Remote answers
use selected text (multi-answers joined in order) through `sessions.sendMessage`;
raw numeric remote answers are refused. Terminal/git access, permission-mode
changes and handoff retain local-only restrictions at their respective entry
points. See [handoff](cross-provider-handoff.md) for its separate send semantics.

The bus hello is republished as `_bus.hello`; App uses its scope for UI gates
such as node wake, with absent scope denying that affordance. A scope label is
not authenticated-host provenance and an advertised method is not proof a
provider is live. Server authorization remains authoritative.

## UI and failure behavior

`S` on a stopped agent resumes it as what it was (`Driver::spawn_as` with
`resume`): over the bus the launch names its session and provider and no
profile, because the hub knows the rest; without a hub the default profile is
used for Claude alone.

`apps/tui/src/app/input/` owns key routing, pickers, navigation, questions and dialogs;
`keys.rs` owns action/name mapping and configurable keybindings. Changes must
round-trip enum and string forms. App dispatch helpers toast and refresh on
success, toast on failure; message send failures can restore composer content.
Do not describe that as transactional rollback of a launched successor or
remote mutation. The composer (`App::input`) belongs to the chat shown
(`composer_for`): `switch_composer` parks it in `drafts` when the user leaves
that chat and restores the next chat's, so text never follows into another
agent. A first message the hub could not confirm is handed back into its
chat's composer or draft (`hand_back`). Every launch shown early is in `App::launches` (proposed id →
`Launch`) until it is confirmed, adopted late, or dismissed. A launch that is
refused, times out, or loses its answer (a bus disconnect after the request
was written is `bus::OutcomeUnknown`, an unknown outcome like a timeout; only
a hub refusal or a failure before the frame went out is a refusal) opens
nothing: its row stays, reading "launch failed" ("may still start" when the
outcome is unknown, "not confirmed" once `LAUNCH_SETTLE` passes, with "it may
have started under another name: check the list before launching again"),
its chat shows why, and its composer holds its first message, a message held
for it, and what was typed. Insert mode is kept, so typed-ahead text lands in
the composer, and a pending key chord is cleared. Enter there sends nothing.
`S` (Respawn) on the row opens the spawn form prefilled with that text; only
submitting it replaces the row, after the form validates, and never for a
launch that is no longer a failed one. `X` (Stop) dismisses the row, in the
chat or the list (where it stops nothing), asking twice when it holds text or
a first message that may have gone. "New agent" is always a blank form. The
first message's fate decides where it goes. Claude's paste, and a managed
launch made to claudemon directly, send it only once the launch is answered
(the managed one carries it on `AppMsg::Spawned`, sent ahead of any held
message by one task, `send_in_order`), so a launch that was not answered
never sent it, and it goes in the composer. Over the bus it rides the launch
request (`Launch::prompt_rides`): when the outcome is unknown it may have
been delivered, so it is shown as such and kept out of the composer, and a
relaunch carries it with a duplicate warning. A failed row is adopted
(`resolve_late_launches`) only when the roster lists its proposed id: there
is no matching by directory or provider. A relaunch form open for it stays
open (so typed keys never become commands) and says the launch started;
submitting it sends nothing. A first message that may have gone stays visible in the chat
(`App::unconfirmed_first`, under the composer); `p` puts it in the composer.
A hub-minted id never overwrites text: drafts are appended (`add_draft`).
Quit asks twice (`Armed::Quit`) while there are failed launches, drafts, held
messages, unconfirmed first messages or composer text, and a repeated `:q`
counts as the second press. In the composer a Ctrl or Alt chord is never
text, except Ctrl+Alt together (AltGr on Windows consoles); only the global
bindings that keep focus there (quit, palette) run. The composer is a
`composer::Composer`: text plus a cursor that is always on a grapheme boundary.
It derefs to `str`, and its rows are what `ui/chat.rs` draws and Up/Down follow.
A paste is one `Event::Paste` (bracketed paste is on for the whole app), and
`App::handle_paste` routes it in the order of `handle_key`: a new text field
needs a branch in both, or pasting into it does nothing. A failed send's text
goes back to its own session (`hand_back`), never the open composer; nothing of
them is persisted. Drafts are pruned only when their session leaves the unfiltered
roster, not when "show all" hides it. A scroll-up read is recorded in
`wide_reads`; a wide read landing with any other limit (asked before a close
or a log rebuild) is dropped, and a reset frees the read slot (`resyncing`).

The Changes pane (`changes.rs`) shows the chat's `file` items, which
`ConvFold` keeps beside its turns: they are no line of the chat and split no
message. An item of a call belongs to the call's turn; a `via: "folder"` one
comes after its turn and goes by its `timestamp`. Items win over the engine's
answer to `sessions.changedFiles`, which adds what came before the held window
(all of an older chat) and why commands were not checked. It is asked on opening
the pane, and from the tick (`ask_changed_files`) when the chat moved and its
agent rests, and twice more while commands were not checked. The answer has each
file only once, with its last change, so a loaded turn without items also keeps
its successful edit calls of files that an item or the answer names. Without
items and an answer, as with an older engine, all edit calls that did not fail
are listed. Line counts come from the calls, joined by call and path.

`ui/` separates chrome, sidebar, dashboard, detail/chat, panes, overlays, review
and runs. Use `modal_rect` to clamp overlay rectangles and test very small
terminals. Rectangle safety does not prove readable text: wrapping must subtract
indentation, and fixed-height prose can push other notices offscreen. Rendered
buffer checks catch those losses; helper-only tests do not. Keep visibility of
node costs, stopping states and crash notices when changing overlay copy.

## Validation scope

The full `apps/tui` suite passed: 451 tests, 2 ignored, including draw-path,
protocol, federation and model-selection cases. This is controlled local
validation, not a live remote TLS/account/provider or interactive-terminal test.
