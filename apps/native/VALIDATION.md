# Native client validation — 2026-09-27

## What the working indicator costs (2026-12-24)

The bouncing `{ | }` against the fading one, and the fading one with fewer
redraws (`motion::breathing`, 160 ms; `/m-next` fades in 16 steps). Means of
two 6 s samples, percent of one core.

| Native, 1300 × 850 | | bouncing | fading | fading, fewer redraws |
| --- | --- | --- | --- | --- |
| Window in front, nothing working | renders/s | 0.7 | 0.6 | 0.5 |
| | UI thread / software GPU | 0.9 / 4.4 | 0.7 / 4.2 | 0.6 / 3.2 |
| 1 working | renders/s | 8.3 | 8.2 | 5.3 |
| | UI thread / software GPU | 5.5 / 85 | 5.4 / 84 | 3.8 / 54 |
| 6 working | renders/s | 8.5 | 8.0 | 5.3 |
| | UI thread / software GPU | 5.9 / 87 | 5.4 / 83 | 3.7 / 53 |
| Another window in front, 1 or 6 working | renders/s | 1.8 | 1.9 | 1.8 |
| | UI thread / software GPU | 1.7 / 20 | 1.6 / 20 | 1.7 / 21 |
| Minimized | renders/s | 0 | 0 | 0 |

| `/m-next`, 390 × 844 at 2x | | bouncing | fading | fading in steps |
| --- | --- | --- | --- | --- |
| Nothing working | frames/s | 0 | 0 | 0 |
| 1 working | frames/s | 60 | 60 | 6.7 |
| | page / GPU process | 2.7 / 3.3 | 2.7 / 3.1 | 1.3 / 1.9 |
| 8 working (7 on screen) | frames/s | 60 | 60 | 6.7 |
| | page / GPU process | 3.0 / 3.9 | 3.0 / 3.8 | 1.8 / 2.0 |
| Tab in the background | frames/s | 0-1 | 0-1 | 0-1 |

Method: Xvfb, Openbox, lavapipe, 4 cores, release builds without LTO, `--bus`
to a separate `native-harness serve --sessions 8 --turns 40` whose rows were
made to report `responding`; per-thread CPU from `/proc`, renders from
`logs/perf.jsonl`. The page ran in headed Chromium against the scripted bus of
`scripts/test-mobile-next-list.mjs`; CPU from `SystemInfo.getProcessInfo`,
frames from `Display::DrawAndSwap` in a trace; no layouts in any case.

The number of indicators hardly matters: one redraws the native window whole.
Other loops on screen (a tool card's loader, the live thinking line) still ask
for 12.5 redraws a second. Not measured: a real GPU, battery, Wayland, macOS,
Windows, a phone, or displays above 60 Hz. The software GPU column is drawing a
real GPU would do, so it is not what a desktop would show as CPU.

## Linux launch and idle cost (2026-12-22)

Three changes to the vendored GPUI (`vendor/gpui/WORKSPACER-PATCHES.md`):
fonts scanned beside the GPU start, render pipelines built once per Wayland
window instead of twice, and no frame loop while a Wayland window has nothing
to draw. Measured under headless sway with lavapipe (a software GPU), 4 cores,
1,952 installed font faces, release builds without LTO; medians.

| Launch to first frame | before | after |
| --- | --- | --- |
| `--rust-local-dir`, warm (10 runs each) | 266 ms | 218 ms |
| `--demo`, warm (12) | 192 ms | 170 ms |
| `--demo`, page cache dropped (5) | 614 ms | 534 ms |

| Idle window, no sessions, 60 Hz (2 runs each, mean) | before | after |
| --- | --- | --- |
| UI thread | 8.6 ms/s, 68 wakeups/s | 1.9 ms/s, 8 wakeups/s |
| Compositor | 7.7 ms/s, 124 wakeups/s | 1.1 ms/s, 2 wakeups/s |

A key pressed after the loop had stopped drew a frame 12 times of 12, in
16-22 ms (before: 14-33 ms). The window also redrew after being hidden on
another workspace and after a resize. One launch, the first after the test
machine was restored from a snapshot, drew nothing for 16 s until a resize;
about 90 more (cold, loaded, fresh compositor) all drew, so a slow first read
of the binary is the likely cause but is not proven. Not measured: a real GPU,
Hyprland, or refresh rates above 60 Hz.

## Stable model names (2026-11-29)

Every model label goes through `model::model_display_name`, so one model reads
the same everywhere however it is reported: `claude-opus-5-5`, Claude Code's
status-line "Opus 5.5 (1M context)", `opus[1m]` and a Bedrock id all normalize
to "Opus 5.5" (with " · 1M" when the window is 1M). A bare alias reads as the
version an alias session was seen running as (`learn_alias_version`, fed by
`Session::merge`, newest per family, never hardcoded), else the family alone.
Routed: session badges and fleet cards (`display_model`), the Claude catalog
rows and picker, title and Diagnose model settings, the model-change notice,
job spawn rows and the Diagnose "answered by" line.

## Terminal typing, hub requests, Match system, document preview, Linux package (2026-11-11)

**Terminal typing.** Typing in an agent's docked terminal was slow, worst in a
debug build. Four costs sat on every key, each now gone:

| Cost | Was | Now |
| --- | --- | --- |
| A delivered key (`sessions.terminalInput` settling) marked the view dirty | one whole-view republish and window re-sync per key | none (`delivered_terminal_input_does_not_republish`) |
| The key press redrew the terminal, then its echo did again | 2 terminal draws per key | 1 |
| Rows were text elements shaped as whole strings | every word of the row reshaped per key | glyphs looked up per cell from a cache kept for the terminal's life; nothing shaped |
| The workspace root redraws with any view in it | sidebar and conversation rebuilt, laid out and painted per draw | the content is its own view (`MainView`), reused while only the terminal changes |

The last needed a vendored fix: gpui-component inputs called `cx.notify()` at
the end of every paint, so any view containing an input was dirty again for
the next frame and could never be reused (`vendor/gpui-component/WORKSPACER-PATCHES.md`).

Measured in a real window: Xvfb, Openbox, lavapipe, `native-harness serve
--sessions 6 --turns 300 --rich-transcript` (echo-only shell), 1300 × 850,
300 keys at 33 per second with `xdotool`, figures from `logs/perf.jsonl`.
"Before" is `c8ef6ab`.

| Build, fixture state | | Window rebuilds | Terminal draws | UI thread |
| --- | --- | --- | --- | --- |
| Release, a session animating | before | 360 | 329 | 31% |
| | after | 76 | 116 | 9% |
| Release, nothing animating (Reduce motion) | before | 341 | 328 | 32% |
| | after | 17 | 127 | 6% |
| Debug, a session animating | before | 167 | 163 | 94% (saturated) |
| | after | 63 | 76 | 42% |

Two seconds after the last key the old debug build had drawn none of the 300
characters; the new one had drawn all of them
([before above, after below](docs/ui-terminal-typing-before-after.png)).
With frame timing temporarily added to the vendored GPUI draw, a debug frame
for one echoed character went from about 80 ms of layout and paint (plus
100–180 ms whenever a word was reshaped) to about 10 ms.

`bench_terminal_echo_latency` (`tests/terminal_shell_hub.rs`, opt in with
`WKS_NATIVE_BENCH_ECHO=<keys>` and `--nocapture`) drives the real embedded hub
and a real shell without a window: key to echo is 3 ms p50 (5 ms p95) at 30 ms
between keys, so the transport was never the delay; view republishes while
typing went from one per key to 0.

Limits: software Vulkan, so the UI-thread share includes the driver's own
submit cost and is not a GPU frame time. While a looping animation is on
screen (a working session's loader) the window still rebuilds every 80 ms for
it, as before; that is what the remaining rebuilds in the animating rows are.
No Wayland, Windows or macOS run, and no hardware GPU.

**Hub UI requests.** `facade.openTerminal` is offered, not refused: the notice
shows the command and **Run in terminal** types it into the terminal of the
session it names, else the selected one. `terminal`, `overview`, `analytics`
and `browser` (http/https, offered) panes open their native counterpart. GPUI
tests: `a_terminal_request_is_offered_and_runs_only_when_the_person_says_so`,
`a_command_for_another_session_waits_for_that_session_and_changes_folder_first`,
`pane_requests_open_their_native_counterpart_and_a_page_is_only_offered`;
model tests in `ui_requests::effect_tests` cover quoting, held multi-line and
Windows-path requests, and dropped control characters. Not captured in a real
window, and not run against a live hub sending the request.

**Match system.** `match_system_keeps_a_theme_for_light_and_one_for_dark` and
`settings_written_before_match_system_load_with_it_off`. The system's change
notification itself was not exercised: the test platform reports one fixed
appearance, and no desktop portal runs in this container.

**Document preview.** Front matter, numbered footnotes, the document's own
pictures inline and heading links across documents:
`wks_native::document` unit tests, and GPUI tests
`previews_render_front_matter_and_footnotes_and_follow_headings_across_files`
and `a_documents_own_pictures_are_read_from_the_session_and_drawn_inline`.
Real window against the fixture hub, which now serves such a document for any
`.md` path: [dark, 1300 × 850](docs/ui-document-preview.png). Other themes and
a real hub's `fs.readImage` were not captured.

**Linux package.** `scripts/package-linux.sh --no-build` packed the release
binary (34 MB archive); from the unpacked archive `install.sh` into a scratch
`PREFIX` wrote the binary, stamp, launcher, icon and licences, the installed
`wks-native --help` ran, and `wks-native-uninstall` left nothing behind. The
workflow step that repeats this on CI has not run yet. The installed app was
not launched from a desktop launcher.

**Suite.** `cargo test --locked --no-fail-fast --features ui-tests --
--test-threads=1`: all pass (307 library, 361 GPUI with 1 ignored, 59 protocol
and every Rust-hub suite; `hosts_hub` now requires `queue.targets` and project
links instead of tolerating a hub without them). `cargo clippy --locked
--all-targets --features ui-tests -- -D warnings`: clean. `cargo fmt --check`
reports three files this change does not touch (`ui/conversation/quotes.rs`, `ui/sessions/sidebar.rs`,
`ui/tests/quoting.rs`) with this toolchain's rustfmt; they were left as they are.

## Session history nests children under their parent (2026-11-10)

In Session history a session another one started is listed right under it,
stepped in 16px per generation (the sidebar's step, six deep at most) with a
hairline thread under its parent's title. A lineage sits where its newest
member puts it and siblings are newest first. A row whose parent is not shown
with it (another project group, filtered out by search or Hidden, or not
loaded yet) stays at the top level, so nothing hides behind a missing parent.
The hub's `sessions.recent` and `sessions.history` rows now carry
`parentSessionId` from the launch record, else the live row
(`docs/session-roster.md`); the live fleet fills it for older hubs. `--demo`
has a two-deep lineage under project-0.

- Real window: `scripts/smoke.py --screen history` under Xvfb with lavapipe,
  1200 × 900, dark. Rows keep full width; threads and indents line up two
  levels deep and under the hover fill. Other themes and narrow widths were
  not captured.
- Native `cargo test --locked --no-fail-fast --features ui-tests --
  --test-threads=1` passes (290 library, 351 UI), including the two nesting
  tests. Hub `cargo test --lib live_controls`: 21 pass, the lineage
  assertions among them; the one failure is
  `summary::an_unwritable_brief_falls_back_instead_of_failing`, which fails
  on a clean tree too when the container runs as root.

## Delegated work keeps a parent working (2026-11-09)

A session whose own turn ended while other agents still do its work no longer
reads Idle or Finished. With a Workspacer session it spawned mid-turn (or one
of that session's own workers), a running provider subagent, or a running
agent, teammate, cloud-agent or workflow task, it reads **Agents working**
(busy colour, with the loader on its card and rail mark) and stays out of
Needs you until they finish; the unopened turn then reads Finished as before.
With only other background tasks (a shell, a watcher) it reads **Background
task** once the turn has been seen: a shell can outlive every turn, so it
never hides Finished and never spins. The roll-up is derived in the client
(`child_agents::delegated`) from the fleet and the snapshot's existing
`subagents`, `background_tasks` and `background_task_list`; the daemon's mode
is unchanged (it deliberately does not ride on ambient tasks), and nothing is
shown while offline.

- `cargo test --locked --no-fail-fast --features ui-tests -- --test-threads=1`
  passes (289 library and 350 UI tests among them), including
  `child_agents::tests::delegated_work_…` and
  `finished_turns::a_session_waiting_on_delegated_work_says_so`.
- Not checked on a display: this container has none, so the card and rail
  were not looked at.

## Finished, not opened: shared `sessionSeen` marks (2026-11-06)

A session whose turn ended while nobody was looking now sits under **Needs
you** as **Finished** (green), next to approvals and questions. Once looked at
it reads **Idle** (muted; this replaces "Ready") and drops to Inactive. The
marks are hub-owned shared view state (`docs/session-roster.md` §7), so
opening a session on one client clears it on every other. The hub adds a mark
only for a turn end it OBSERVES (working → idle/stopped), so upgrading or
restarting lights nothing up. Native sends `sessionSeen.mark` for the open
conversation on a focused window, once per finished turn, and on window
activation. Hubs without the methods are skipped (`may_call`). Subagent rows
say Idle too; the composer's own "Ready" hint is unchanged. `--demo`
(`sidebar_mix`) serves the methods with four finished, unopened sessions.

- Hub: `cargo test --lib session_seen` (3) and `--test session_seen` (over the
  real bus: observed turn end, another client's mark and event, restart)
  pass; `auth_composition` passes with `sessionSeen.mark` acknowledged as a
  triage actor. The full hub run fails only
  `live_controls::summary::an_unwritable_brief_falls_back_instead_of_failing`,
  which fails on a clean tree too (the container runs as root, so the
  "unwritable" file is writable). `history_controls` failed once under
  parallel load and passes alone with and without this change. Hub Clippy on
  this toolchain flags many untouched files; the changed files are clean.
- Registries: `hub-vocabulary.json` (methods, view/triage scopes, the
  `sessionSeen.changed` topic), `contracts/backend-capabilities.json`, the
  regenerated `brain-capabilities.json`, `authorization-compositions.json`,
  and desktop's parameter policy and composition decisions. Desktop's 11
  registry/parity suites pass (95 tests).
- Native: unit tests 288 passed; `--features ui-tests` 349 passed, 1 ignored
  (new `finished_turns`: Needs you while unseen, no mark from a background
  window, one mark once focused, Idle/Inactive once cleared, Working
  outranks a mark). `--tests -- --test-threads=1` all pass (`protocol.rs`'
  strict fake hub answers the new connect read). Strict Clippy and rustfmt
  clean.

Real windows: private Xvfb, Openbox, lavapipe, `--demo`, debug build.
[Full list, dark](docs/ui-sidebar-finished-full-list.png) (one tall window
cut into two columns), and
[after opening Worker 14](docs/ui-sidebar-finished-opened.png): Needs you
drops from 9 to 8 through the fixture's `sessionSeen.changed`.

## Sidebar groups: Needs you, Working, Inactive (2026-11-06)

Replaced since by one list with a mark on each row
(`docs/triage-view-and-lookout.md`).

The docked sidebar groups sessions under short headings with counts. **Needs
you** (amber: a pending approval or question) comes first, then **Working**
(mid-turn, starting, or running background tasks), then **Inactive** (ready
for a prompt, or ended). Needs you and Working are ordered newest made first
(`started_at`); Inactive is most recent activity first (`updated_at`, falling
back to completed/started). A lineage moves as one: a manager and its workers
sit in the most urgent group any member is in, and Inactive ranks a lineage by
its latest member. Children stay nested, newest made first. Missing times keep
the hub's order. The order lives in `navigation::session_sections`, and
`visible_sessions` (keyboard next/previous, first/last, portrait, bus) follows
it. The docked list moved from `uniform_list` to a variable-height `list` so
headings are short; it re-measures, keeping its scroll offset, only when the
heading positions change. The rail keeps `uniform_list` and has no headings
(its avatars run in the same order). Debug selectors (`sidebar-session-N`…)
count sessions and children only, so headings never shift them.

`--demo` (and `native-harness serve --sidebar-mix`) now staggers live
sessions' creation and activity times and mixes approval, question, working,
idle and ended states.

- `cargo test --features ui-tests --bin wks-native`: 348 passed, 1 ignored.
  Two tests changed expectations on purpose: the fleet test now expects the
  mid-turn fleet above the idle unrelated session, and the subagent stability
  test counts rows without headings.
- `cargo test --no-fail-fast --tests -- --test-threads=1`: all passed (the
  embedded-backend tests clash when run in parallel, as before).
- New unit tests in `navigation::sidebar_tests` cover group order, lineage
  promotion and Inactive ranking. `cargo clippy --all-targets --features
  ui-tests -- -D warnings` and `cargo fmt --check` are clean.

Real windows: private Xvfb, Openbox, lavapipe, `--demo`, debug build.
[Dark 1200×900](docs/ui-sidebar-sections-dark.png),
[Catppuccin Latte 1200×900](docs/ui-sidebar-sections-latte.png),
[full list, dark](docs/ui-sidebar-sections-full-list.png) (one tall window, cut
into two columns). Limits: no Windows/macOS or hardware-GPU capture; group
moves during a live session were checked by tests, not by capture.

## Hosts view and launch host picker (host work queue, 2026-11-04)

Built against `docs/host-work-queue.md`. A Hosts page (`g o`, sidebar rail and
footer) shows one card per host, this hub first and then federation peers from
`queue.list {includePeers}` and `queue.targets`: CPU, memory and IO pressure
meters (filled as a share of the gate's limit), available memory, free disk,
slots, gate state and reasons, connected/dispatch badges, and that host's queue
with Cancel on queued items. The owner edits the six `queue.*` limits inline;
a refusal shows in the editor. `hosts.*`/`queue.*` events are watched only while
the page is open and folded into a live overlay; a 10s re-read is the fallback.
Unknown metrics render as "—", never 0, and a hub without the methods reads as
"Not supported by this hub". New Agent gains a Run on picker (This machine with
"Queue if busy", each peer, Best fit), shown only when the hub answers
`queue.targets`; This machine without queueing keeps the direct `launch.spawn`
path. Queued launches submit `queue.submit {kind:"spawn"}` and open Hosts with
where the item landed. Jobs show a job's host (inline when blank) and priority.

- `cargo test --locked --features ui-tests --no-fail-fast -- --test-threads=1`:
  all passed (274 library, 341 GPUI with 1 ignored, 58 protocol, and every
  Rust-hub suite including the new `hosts_hub`).
- `cargo clippy --locked --all-targets --features ui-tests -- -D warnings` and
  `cargo fmt --check`: passed.
- `hosts_hub` runs the view's reads and the owner's writes against the real
  Rust hub at `1ed4f61`, which does not serve `queue.targets` yet; the test
  accepts that as unsupported (picker hidden) until it lands.
- No real-window capture in this pass.

## Stable finished children and Clear (#29, 2026-10-05)

Finished provider-native children used to leave the sidebar when the parent's
turn ended. They came back only while open from the chat. A fleet read served
before a newer `sessions.snapshot` also rolled a finished child back to running
(or dropped a new one) until the next event, because the pending-read overlay
did not carry `subagents`. Both are fixed, and Native keeps the newest 32
children rather than the first 32. Finished children offer device-local
**Clear**; the parent offers **Clear finished children**. Clear is separate from
the shared archive and sends no command.

`native-harness serve --rich-transcript --child-lifecycle` finishes the first
session's children, ends its turn after about 4s, and replays that identical
snapshot every 1.5s. In a private Xvfb with an isolated config, the real debug
binary kept every finished row through sibling focus, parent refocus, opening a
child and returning, and replays (`docs/ui-child-rows-focus-stable.png`). Clear
and Clear finished stayed stable through replays and focus changes, and left the
running Workspacer child with Archive (`docs/ui-child-clear.png`,
`docs/ui-child-clear-finished.png`). The marks were saved under the hub scope
with `archived` untouched. All eight themes are in
`docs/ui-child-clear-all-themes.png`. GPUI regressions cover focus/turn/replay
stability, no emitted commands on Clear, reactivation, restart evidence,
lineage context and History's **Show in sidebar**. A protocol regression covers
the fleet-overlay race; it fails without the controller change.

## Native visual redesign (2026-09-29)

The user's visual reference informed a flatter native layout. Dark uses near
black surfaces, neutral selection and restrained blue accents. The chat header
is a slim breadcrumb row with compact actions; project-first session rows replace
the old accent bars, and search sits directly in the sidebar. Settings and agent
setup use sections separated by rules instead of large filled cards.

The composer keeps attachment controls in its footer, displays a focus outline,
and labels messages sent during work as queued. Tool details start collapsed,
except failures, and preserve call-ID expansion and scroll anchors. Recorded
timestamps remain visible; absent timestamps no longer add placeholder labels.
File previews use quiet inline links, copy actions use tooltip-labelled icons,
and turn summaries include change totals and a link to the current Changes view.
Approvals retain expandable request details. The sidebar adapts to narrow
windows and explains empty filters with a reset.

Typography uses bundled Inter and JetBrains Mono with their OFL licenses.
Settings includes searchable interface/code font pickers, conversation sizes,
a live preview and reset. Preferences persist, older settings receive the new
defaults, and palette changes preserve selected fonts. A GPUI regression checks
font picker confirmation, draft preservation and typography across themes.

The final chat pass adds calmer Markdown spacing, round bullets, a restrained
heading scale, smaller icons, hover copy actions, rounded user messages and a
rounded composer with a circular send action. Successful sends no longer leave
“Request accepted” at the top; errors and queued setting changes remain visible.

Markdown file links now request a preview from the selected session's host and
show its contents above the composer. A small, documented GPUI Component patch
adds an optional link callback and list marker while preserving the upstream
Markdown parse cache and selection across paragraphs. An interaction regression
checks that selecting link text does not open it, clicking does request the file,
and the returned preview renders. A real X11 click also opened the README preview.

Validation of the final source:

- Application and harness build passed with the default Rust backend.
- Complete native suite: **125 passed** (53 library, 42 GPUI interaction,
  27 protocol, 3 Rust-host tests).
- Clippy with warnings denied, rustfmt and diff whitespace checks passed.
- Real Linux windows checked under isolated Xvfb with software Vulkan, using
  the rich-transcript fixture: dark, light and Nord; chat, tool details,
  settings and setup; sizes from 720 × 480 to 1200 × 800. Keyboard compose/send
  and scrolling were exercised. Captures caught and corrected setup helper
  text clipping and scrollback showing behind composer shortcut hints.
- Witness returned no native selection, so the full suite was used.
- Pulled main to `4fd429ab` before final checks. A fresh desktop window was
  launched with `--local`; its embedded claudemon and Rust hub expose four owned
  listeners, the facade reports embedded transport and launch readiness, and
  the window shows Connected. A read-only probe of that hub also passed. A
  separate Rust probe checked connection and joined shutdown with all four
  ports released; it launched no agents.
- Running tool indicators now rotate continuously using a stable call/session
  animation key; Done and Failed remain static. The rich fixture retains a
  running subagent for this check. An actual X11 window passed
  `--animation-region 326,295,16,16` at 1200 × 800: four distinct captures of
  only the spinner pixels, 130 ms apart. The full native suite and Clippy
  passed again after this fix. `scripts/smoke.py --animation-region` accepts
  x,y,width,height for repeating this visual regression check.

Saved captures: [chat](docs/ui-polish-chat.png),
[tool details](docs/ui-polish-tools.png), [compact chat](docs/ui-polish-compact.png),
[settings](docs/ui-polish-settings.png), [agent setup](docs/ui-polish-setup.png),
[file preview](docs/ui-polish-file-preview.png).
The standalone vendored component test command could not run offline because
its optional `rust_decimal` dependency was not cached; the native build and GPUI
interaction tests exercised the patched renderer.

These are fixture UI checks, not hardware performance measurements or fresh
Windows/macOS runtime verification.

## Embedded backend and launch controls

Current change validation:

- `cargo test --locked --features ui-tests`: **48 passed** — 16 core/host,
  15 GPUI, and 17 protocol tests.
- `cargo test --locked --manifest-path services/claudemon/Cargo.toml --test embedded`:
  passed. Exercises channel commands, listener readiness, failed startup/restart,
  a real disposable PTY child, and shutdown with a stalled HTTP request body.
- `go test ./cmd/workspacer` and `go test -race ./cmd/workspacer`: passed.
- `go test ./internal/capspec`: passed.
- Formatting and diff whitespace checks: passed.
- `native-harness embedded-probe` against actual hub/brain/MCP binaries: passed
  with isolated configuration/database, four Claude family choices, zero agents
  launched, and all four owned listener ports released after shutdown.

Independent review fixed bounded shutdown admission, cleanup error preservation,
shared idle-usage configuration, and GPUI termination-hook ownership. The actual
stack smoke exposed Tokio `Child::wait` closing the parentwatch stdin pipe;
separate pipe ownership fixed it, a real-child regression passed, and the full
smoke passed afterward.

This run did not execute a real provider/model conversation or test macOS/Windows
on those operating systems. The provider and performance results below describe
the earlier client baseline, not the new embedded mode. The current native build
also emits an existing handoff formatter deprecation warning under its resolved
`time` version; compilation succeeds.

## Initial-client automated checks

- `cargo test --locked --features ui-tests`: **20 passed** — 4 model,
  11 WebSocket/controller/live-harness, and 5 GPUI tests.
- `cargo clippy --locked --all-targets --features ui-tests -- -D warnings`: passed.
- `cargo build --locked --release --bin wks-native`: passed, followed by the
  real-window smoke against the optimized executable.
- Rust formatting, Python harness syntax, workflow YAML, and diff whitespace:
  passed.
- Independent reviewer rechecked allocation bounds, stream reset/readiness races,
  revision collisions, draft handling, and live-test targeting. Reported issues
  were fixed and received regressions; no remaining reviewed blocker.

The tests use actual loopback WebSockets and GPUI's window/input harness. They
exercise protocol ordering and rendering behavior rather than asserting only
helper return values. Witness initially reported the new app as unmapped; the
complete native suite was run directly.

## Real-provider check

The repeatable `scripts/live-stack.py` command started an isolated hub, brain,
and claudemon using temporary configuration, database, and loopback ports. Global
hook installation was skipped and the tool facade was explicitly disabled for
the no-tool prompts. The running production hub's credentials were not changed.

**Codex passed:**

1. Launch a disposable stream session and receive `NATIVE_TEST_READY`.
2. Send through the production native controller and receive `NATIVE_FOLLOWUP_OK`.
3. Reconstruct the conversation in a fresh client, without its previous cache.
4. Open that session in the actual GPUI window and capture its rendered text.
5. Shut down the native window and isolated backend; temporary state was removed.

The final live controller exercise took **14.159 seconds**, including provider
startup and two model replies; the first reply arrived at 11.866 seconds. These
are not UI latency measurements. [The captured window](docs/live-codex.png) shows
both assistant responses and the connected test session.

Claude was attempted but could not authenticate: its local OAuth session was
expired and could not be refreshed. That test did not pass. The harness terminated
the failed disposable session and shut down its isolated backend.

## Performance scope

The reducer benchmark covers a 5,000-item initial snapshot, 20,000 streaming
events, and periodic immutable UI snapshots. Its bounds are asserted independently
of timing: at most 2,000 retained rows / 4 MiB text, with clipped allocations also
bounded. Run the JSON benchmark command in README for measurements on your machine.

Final optimized reducer sample on this Linux host: **12.1 µs p99** per event/
periodic snapshot handoff, 20,000 events in 24.97 ms, and 1,530 retained rows /
4,192,600 text bytes. Initial 5,000-item construction/folding took 65.89 ms.
This sample excludes text layout, GPU work, network traffic, and process RSS;
it is a reproducible workload measurement, not a hardware-independent guarantee.

Native window smoke passed under Linux Xvfb + Mesa software Vulkan, including
focus, resize, typing, send, and a nonblank pixel capture. This validates a real
window but is not representative hardware GPU performance. The release binary was
26,271,608 bytes. Its fixture smoke observed window appearance at 504 ms,
132,247,552 bytes RSS, and 12.7% of one CPU core over a three-second sample after
a three-second settle. This includes the in-process fixture and CPU-based Vulkan
rendering, and does not establish steady-state hardware idle CPU or a speedup
over Electron. Representative desktop GPU measurements remain necessary.

Windows/macOS build-and-test jobs are configured, but were not executed locally.
Live permissions/tool approvals, PTY terminals, and remote TLS/account setup are
outside this recorded live check. The first implementation's scope and remaining
features are listed in README.

## Native everyday-workflow pass (2026-09-27)

The full native UI/protocol suite and Clippy with warnings denied were run. New
regressions cover upload/session binding, failed-send drafts, stale reads, resume
and termination, model/context preservation, literal answers, setup return, text
paste, bitmap conversion, and lossless long-message history.

The affected Go brain, MCP, bus and capability-specification packages passed.
Windows payload tests passed, including NSIS fixture compilation; the Windows
installation smoke now also asserts notification-identity registration/removal.
Actual Windows notification/bitmap-clipboard delivery and macOS OS integration
were not run on this Linux host. A separate claudemon answer-regression build
ran out of workspace disk space; the Go forwarding and native wire regressions
passed, but that additional daemon test did not execute.

Real GPUI windows were captured under Xvfb/software Vulkan in dark, light and
Nord, including 720 × 480. The standalone vendored component test command could not run offline because
its optional `rust_decimal` dependency was not cached; the native build and GPUI
interaction tests exercised the patched renderer.

These are fixture UI checks, not live provider/account
or hardware-performance measurements.

Witness selects no native tests, so the complete native suite was used. Its CLI
runner also chose root-relative Go invocations and Jest for desktop TypeScript;
those generated invocations failed before testing. The affected Go packages
were run directly from services/hub instead.


## Rich transcript pass (2026-09-28)

- Full native suite: **83 passed** (34 core, 26 GPUI interaction, 23 protocol).
  Added cases cover paired and failed tools, bounded structured payloads,
  snapshot row reuse, lossless large tool history, thumbnail decoding, literal
  attachment/file targets, inert card HTML, queued acknowledgement, session
  reading restoration, and owner-validated response actions.
- Native Clippy with warnings denied and rustfmt checks passed. The embedded
  claudemon dependency still emits its pre-existing `time::format_description`
  deprecation warning; native code has no Clippy warnings.
- Linux real-window smoke passed under Xvfb/Mesa software Vulkan against the
  new `native-harness serve --rich-transcript` fixture. Inspected captures of
  the response card/table and attachment preview. This is not a hardware GPU
  performance measurement or a real-provider round trip.
- All three Windows payload tests passed locally, including compiling the NSIS
  fixture with the same checksum-verified compiler resolved for CI. Actual
  Windows install/backend/uninstall behavior remains the hosted release smoke's
  responsibility.
- Witness selected no native tests and reported the files as unmapped, so the
  full native suite was run rather than treating the empty selection as a pass.

The prior release's Windows packaging failure was a Chocolatey NSIS lookup
failure, before installer compilation. The release workflow now resolves NSIS
from the desktop packaging toolchain and carries its `NSISDIR` into packaging.

CI screenshot inspection also caught a GPUI Component 0.5.1 double-parse issue:
its HTML minifier emits decoded text without re-escaping it. Native literal text
and sanitized card text now encode for both parser passes. A regression verifies
that tags/entities remain literal and escaped image/script text cannot become
active nodes. The corrected literal text was checked in a real-window capture.

## Turn-summary helper measurement (2026-09-29)

The visible turn footer calls `transcript::turn_changes`. It previously called
`Tool::changes`, built every inline diff line, and discarded those strings while
aggregating file names and added/removed counts. The summary now uses the same
parser with diff construction disabled. Inline tool details still retain their
full diff. Semantic tests cover Edit, MultiEdit, Write, multi-file patches,
context-only files, repeated paths, failed tools and incomplete tools.

Reproduce the workload with `native-harness bench-turn-summary --tools 200
--lines 80 --iterations 200` (see README for the Cargo invocation). It uses
558,100 bytes of synthetic completed edit input, five warmups, and checks both
line totals and absence of diff payloads in its summaries.

On this Linux container, using the same **unoptimized development profile**
(`debug_assertions: true`) before and after the change:

| Metric | Before | After |
| --- | ---: | ---: |
| p50 helper time | 18.413 ms | 9.512 ms |
| p95 helper time | 18.789 ms | 9.827 ms |
| p99 helper time | 18.991 ms | 9.986 ms |
| 200 measured iterations | 3.693 s | 1.909 s |

This is one bounded helper comparison, not a GUI frame-time, release-build or
Electron comparison. It excludes layout, painting, GPU, network and provider
work. It does not establish that the native client feels faster than Electron.
The complete display-independent native library suite passed (37 tests); no
new GUI build or hardware measurement was performed for this change.

## Reconciled native chat polish (2026-09-29)

Integrated the `0c89afff` chat polish with main's rich transcript, native feature
screens and Rust backend. Individual highlighted tool cards now consume the
existing structured tool model, while response cards, guarded host actions,
attachment previews, retained history, reading bookmarks and turn-file summaries
continue through the shared rich renderer. Floating header/composer measurements
and live scroll-anchor remapping coexist with saved per-session reading state.

Validation on Linux:

- `cargo test --locked --features ui-tests --no-fail-fast`: **121 passed**
  (52 library, 39 GPUI interaction, 27 protocol, 3 Rust-host tests).
- `cargo clippy --locked --all-targets --features ui-tests -- -D warnings`:
  passed. Simplified an existing stale-request Boolean guard without changing
  its behavior; all 27 protocol tests passed again afterward.
- `cargo fmt --check` and `git diff --check`: passed.
- Native application and harness link checked with the default Rust backend.

The recovered regressions cover floating composer growth at normal and minimum
window sizes, scrollback through updates, keyboard paging, visible-tail follow,
call-ID expansion through snapshot/result updates, real syntax grammars, pinned
session creation, server timestamps and persisted durations. Additional coverage
preserves timestamp-free streaming row identity and namespaced/camel-case edit
inputs. Existing rich-content, attachment, history, response-action and backend
ownership tests remain enabled.

Witness returned no usable selection from its original-checkout index; the full
native suite was used. The X11 real-window smoke was not run on this host because
Xvfb/xdotool are unavailable. Windows/macOS runtime checks remain CI coverage;
this validation does not claim fresh cross-platform or hardware GPU results.


## Centered chat and compact elevation (2026-09-30)

Transcript, header and composer now share the same centered 900 px content
column and gutters. Virtual-list items stay full width so their content can
center inside the viewport. At short, narrow sizes the sidebar uses 200 px,
approval controls share a compact heading row, and the composer omits the
shortcut footer. The dock retains its measured scroll geometry and has a
45 percent height cap in short windows. Floating composer, approval and jump
controls use palette-specific shadows; Allow once uses the primary color.

Validation on Linux:

- `cargo test --locked --features ui-tests --no-fail-fast -- --test-threads=1`:
  **126 passed** (53 library, 43 UI/lifetime, 27 protocol, 3 Rust-host).
- The new GPUI regression checks matching chat/composer edges, viewport center,
  and conversation space with an approval at 1600 × 900, 1000 × 700 and 720 × 480.
- Formatting and diff whitespace checks passed.
- Real X11 windows rendered the rich fixture in Dark, Light and Nord at
  720 × 480, plus Dark at 1600 × 900. Captures were visually inspected.
- Parallel full-suite runs failed the existing scroll-to-end follow test;
  the isolated test and complete serialized suite passed. The concurrency
  sensitivity remains unresolved and this pass does not claim parallel green.

The host needed an isolated Cargo cache and locally extracted Linux libraries.
These did not change repository dependencies or build configuration. Window
checks used Xvfb/software Vulkan, no real provider, and do not establish
hardware performance or Windows/macOS runtime behavior.

Captures: [wide](docs/ui-centered-wide.png),
[compact Dark](docs/ui-centered-compact-dark.png),
[compact Light](docs/ui-centered-compact-light.png),
[compact Nord](docs/ui-centered-compact-nord.png).


## Sidebar hierarchy and collapse (2026-09-30)

Expanded navigation now uses 64 px session rows: title first, then project and
non-routine status. Provider and full path remain available in tooltips. Selected
rows retain their highlight on hover. A per-window collapse toggle switches to a
56 px icon rail with two-character session initials, status indicators, navigation,
search expansion, settings and the paused-connection wake control. Both layouts
reuse the same filter, selection command and scroll handle. Search expansion
focuses the existing input; it does not replace the query or composer.

- Full native suite, serialized: **128 passed** (53 library, 45 UI/lifetime,
  27 protocol, 3 Rust-host). New interaction coverage verifies preservation of
  drafts/filters, search focus, rail width and explicit session selection.
- Rust formatting, diff whitespace and Python syntax checks passed.
- Real X11/software-Vulkan rich-fixture windows were inspected at 1200 × 800
  expanded and 720 × 480 collapsed. The smoke script moves the pointer away
  after its scripted click so a displaced control tooltip does not obscure the
  resulting layout.
- Witness left these files unmapped, so the full suite was run. This retains
  the serialized-test scope and cross-platform limitations recorded above.

Captures: [expanded](docs/ui-sidebar-expanded.png),
[collapsed](docs/ui-sidebar-collapsed.png).


## Loading, empty and recovery states (2026-09-30)

The conversation distinguishes workspace startup, session-list loading,
conversation loading, unavailable reads, a fresh conversation and an empty
workspace. Existing rows remain visible through automatic reconnection with a
status banner. Intentional pauses stop the progress animation and expose the
existing generation-bound wake action only for a resumable connection. Refresh
is disabled while a read is already running or ordinary reconnect is underway.
Drafts remain editable offline and retry/first-message actions retain them.
Pinned unavailable sessions and ended empty sessions have separate guidance.

`View.sessions_loading` follows actual fleet request admission, completion and
disconnection. Explicit Refresh publishes conversation loading; routine polling
does not disable the composer. Successful reads clear their matching read error
without clearing unrelated action feedback.

- Complete serialized native suite: **132 passed** (53 library, 48 UI/lifetime,
  28 protocol, 3 Rust-host).
- New GPUI interactions verify startup/loading/empty distinctions, retry and
  composer focus without draft loss, cached scrollback during reconnect, and an
  explicit click for a paused connection's wake action.
- A real loopback WebSocket regression delays replies, fails a conversation
  read, retries and verifies loading flags plus recovery/error clearing.
- Formatting and diff whitespace checks passed. Witness left these files
  unmapped, so the full native suite was run.
- Real X11/software-Vulkan windows were inspected for the empty workspace,
  compact first connection and reconnection retaining rich transcript content.
  Fixture connections only; no provider/model call or Windows/macOS runtime
  verification. The serialized-test and hardware-performance limits above apply.

Captures: [empty workspace](docs/ui-state-empty.png),
[connecting](docs/ui-state-connecting.png),
[reconnecting](docs/ui-state-reconnecting.png).


## Rounded surfaces and keyboard interaction (2026-10-01)

Native palettes now define shared 12 px control, 16 px panel and 24 px composer
radii, plus primary hover/pressed colors. Input outlines are quieter, file
previews use elevation instead of a hard frame, and compact dock spacing keeps
the full composer visible with the reserved focus stroke. Session rows budget
68 px for the stroke and two lines of readable metadata.

Shared controls, session/project rows, theme tiles, tool toggles and file actions
join Tab order when enabled. GPUI owns Enter/Space release activation through
the existing click callbacks. Focus changes a reserved transparent border to
an accent stroke without changing geometry. Session control IDs use session
identity rather than list position. Editing and control focus have distinct
sidebar hints.

The vendored component button renderer now uses its computed hover foreground,
replacing an accidental hardcoded red. Component focus rings use the native
accent at 80 percent opacity. Both changes are recorded in WORKSPACER-PATCHES.md.

- Full serialized native suite: **134 passed** (53 library, 50 UI/lifetime,
  28 protocol, 3 Rust-host).
- New interactions cover Tab traversal, disabled-action skipping, Enter/Space
  key-release activation, unchanged focused bounds, retained drafts and one
  explicit session-selection command. Existing send, input, popup and scroll
  regressions remain enabled.
- Rust formatting, diff whitespace and Python syntax checks passed. Witness
  left the sources unmapped, so the full native suite was run.
- Visually inspected actual X11/software-Vulkan captures: Dark keyboard focus,
  compact Light primary hover, and Nord settings/typography. The smoke CLI now
  accepts --keys and --hover for repeatable control-state captures.
- Pixel inspection caught a zero-blur shadow producing no focus ring in Blade;
  the reserved border avoids that shader path. The first-frame test also caught
  an unsafe dispatch-context lookup in the footer; it now reads owned focus
  handles. Both were fixed before publication and the complete suite passed.

These are fixture window checks, not real-provider or hardware-performance
measurements, and do not add Windows/macOS runtime verification. The serialized
suite limitation recorded above still applies. The standalone vendored component
suite was not run; native tests/builds exercised the patched component.

Captures: [Dark focus](docs/ui-rounded-focus-dark.png),
[compact Light](docs/ui-rounded-compact-light.png),
[Nord settings](docs/ui-rounded-settings-nord.png).

## Codex model display, chat parsing and ordinary child spawning (2026-10-01)

The new-session picker preserves live Codex labels and exact launch IDs, identifies
the reported default, and exposes discovery failures and empty catalogs. A read-only
query to the installed Codex app-server returned eight visible models; this checks
the installed CLI's catalog shape, not every account or future model availability.

Live chat and History now retain raw Codex patches, deleted-file unified patches,
per-file patch headers, namespaced write/edit aliases, command stderr and empty
failed results. Tool previews share patch boundaries with changed-file summaries.
Workspacer spawn calls show the child's first message and offer an explicit child
session action only when the successful receipt names an available fleet session.

- Complete serialized native suite (`cargo test --locked --features ui-tests --
  --test-threads=1`): **142 passed** (60 library, 51 UI/lifetime, 28 protocol,
  3 Rust-host). Coverage includes raw/MCP spawn receipts, failure guards, file
  summary parity, exact model selection and child navigation without draft loss.
- Shared hub `launch_instructions`, `local_spawn` and `models` targets:
  **13 passed**. Inert Claude/Codex fixtures exercise the parent's authenticated
  MCP `spawn_agent`, host-derived lineage, queued first message, recorded tool
  receipt, progress/completion wakes and Codex first-turn skill pointers.
- Rust formatting, diff whitespace and Python fixture syntax checks passed.
  Witness left changed sources/fixtures unmapped; the full native suite and
  explicitly selected backend integration targets were run. This is not a claim
  that the complete shared hub suite was run.
- Actual X11/software-Vulkan rich-fixture windows were inspected for Markdown,
  code highlighting, file-change estimates, approval controls and response-card
  tables. Linux build libraries were extracted into a temporary sysroot because
  this environment lacked system development packages.

No real provider session or model call was made. Windows/macOS runtime and
hardware-performance checks remain outside this validation. Existing serialized
suite and retained-content budget limits still apply.

Captures: [chat](docs/ui-chat-parsing-review.png),
[response card](docs/ui-chat-response-card-review.png).

Publication integration check: rebased onto `b06a333a` to retain its new-session
flow, home-directory model discovery and provider-echo reconciliation. Updated
three model test fixtures and the explicit-project model-request expectation.
The complete serialized native suite on the merged source passed **152 tests**
(62 library, 59 UI/lifetime, 28 protocol, 3 Rust-host). The captures above record
the earlier parsing batch; they were not regenerated for the merged UI.
The 13 selected shared-hub checks also passed on the merged source. Reviewed the
new `launch.models.useHomeDirectory` selector in the parameter-policy
fixture; the source scanner and all 34 capability-checker tests passed.

## Inline Workspacer and provider-native child cards (2026-10-01)

Children share compact dispatch cards with distinct bot/terminal source icons.
Reported status, activity, runtime model, cumulative usage and elapsed time update
without changing the parent's draft or reading position. Exact dispatch anchors
support several children; ambiguous children stay in a separate section. Native
provider IDs never become Workspacer session IDs. Child transcript previews are
bounded, read-only and parent-scoped, with explicit refresh and request fencing.

Standalone Claude discovers exact-session sidecars under registered roots without
requiring global hooks. Child hooks/artifacts enrich metadata without taking the
parent's mode, pending decisions or busy counters. Detached children survive
parent idle; completion requires child evidence. Artifact/meta reads reject
redirected paths and oversized payloads. Reported zero usage remains distinct
from absence, unknown starts omit duration, and trimming retains sequence offsets.

- Full serialized native suite against the extended backend: **164 passed**
  (72 library, 60 UI/lifetime, 29 protocol, 3 Rust-host).
- Full claudemon library suite: **908 passed, 4 ignored**. Subsequent focused
  checks covered scan/hook races and canonical path identity; the final exact
  metadata-anchor/subsecond update passed **3 child tests plus 2 Claude/Codex API
  tests**, using native-lock dependency versions in a temporary test crate.
  Tracked lock files were preserved. No real provider or model call was made.
- Formatting, diff whitespace and smoke-script syntax checks passed. Witness
  leaves native/new backend files unmapped, so the suites above were selected
  explicitly rather than reporting empty selection as a pass.
- Actual Linux X11/software-Vulkan windows were inspected at 1200 × 800 and
  720 × 480, including multiple children, distinct source icons and an opened
  native transcript with paired tool output. The smoke CLI supports repeated
  `--click` for capture sequences. GPUI's debug-bound map retains removed
  selectors; interaction tests use newly painted transition markers alongside
  actual request/ownership checks.

These are fixture/recorded-artifact checks, not live-account, GPU-performance or
Windows/macOS rendering verification. The final metadata-only backend refinement
was checked with focused daemon tests after the complete native run.

Captures: [child cards](docs/ui-inline-child-cards.png),
[native child transcript](docs/ui-native-child-transcript.png),
[compact](docs/ui-inline-child-cards-compact.png).

Publication lint follow-up: native platform tests passed, then CI's strict Clippy
gate identified identical color branches and a redundant fixture-init closure.
Combined the equivalent branches, used the direct init function, and moved the
fixture test module below production items. Full local native Clippy passed with
`--locked --all-targets --features ui-tests -- -D warnings` on Rust 1.98.1.

## Tool activity groups and timestamp footers (2026-10-01)

Tool headers retain reported descriptions and show concrete commands, paths and
search targets. Three or more consecutive regular calls collapse into activity
groups with category counts, latest action and running/failure status. Groups
contain at most 12 calls to bound expanded GPUI work. Skill, agent and workflow
dispatches remain independent. Expansion keeps call identities, drafts and raw
transcript indices; tool expansion invalidates the owning group slot.

Message timestamps now follow content in live chat, History and child previews,
including user/tool/plan/fleet and literal-text return paths. Tool output
timestamps follow output. Settings → Chat → 12-hour clock persists an AM/PM
preference with a backwards-compatible 24-hour default. Shared duration labels
use milliseconds below one second.

- Complete serialized native suite: **181 passed** (80 library, 66 UI/lifetime,
  3 background-process, 29 protocol, 3 Rust-host).
- Strict all-target Clippy with UI tests, application/harness build, Rust
  formatting and diff whitespace checks passed.
- Regressions cover grouping boundaries and bounded bursts, tool/group expansion
  without backend commands or draft loss, timestamp footer geometry, readable
  descriptions, clock preference round trips, date/AM/PM formatting and the
  999ms → 1s boundary.
- Witness returned no selection for these native files; the full native suite
  was used. Actual X11/software-Vulkan windows were inspected with the existing
  rich-transcript fixture, extended with a third adjacent call and timestamps.
  Separate X displays are required for simultaneous smoke runs; automatic
  display selection collided during an initial capture attempt.

Captures: [collapsed activity](docs/ui-tool-groups-collapsed.png),
[expanded activity](docs/ui-tool-groups-expanded.png). These are Linux fixture
checks, without live-provider/model calls or Windows/macOS rendering validation.

## Desktop-parity chat Markdown (2026-10-02)

Chat Markdown now matches the Electron renderer: bright bold/italic over a dimmer
`prose` body color, accent inline code on a faint background in the mono font,
accent bullets/muted ordered numbers, underlined h1/h2, 1px rules, and bordered
code blocks with a language header. Syntax colors follow the appearance:
GitHub Dark/Light Default (the desktop shiki themes) and a Nord palette.

Three defects found while verifying, all fixed:

- Bundled Inter/JetBrains Mono are variable fonts and GPUI renders only their
  default instance, so `**bold**` and semibold headings were regular weight.
  Static Medium/SemiBold/Bold (and Mono Bold) instances are now embedded and
  regenerated by `scripts/prepare-fonts.sh`.
- Vendored TextView gave every root block `is_last`, removing all paragraph gaps
  in chat Markdown.
- Vendored TextView kept its creation-time highlight theme across style
  updates; appearance switches now re-highlight existing code. Unstyled tool
  previews now pass the theme highlighter too.

- Complete serialized native suite: **183 passed** (80 library, 68 UI/lifetime,
  3 background-process, 29 protocol, 3 Rust-host), including new appearance →
  syntax-theme and rich-Markdown render coverage.
- Strict all-target Clippy with UI tests and Rust formatting passed.
- Real windows were captured with the `--rich-transcript` fixture on a headless
  Hyprland output (Wayland, not X11) in Dark, Light and Nord, before and after
  the font fix. Captures: [dark](docs/ui-chat-markdown-dark.png),
  [light + nord](docs/ui-chat-markdown-light-nord.png). No live-provider calls or
  Windows/macOS rendering checks.

## Work cards and quiet timestamps (2026-10-02)

Adjacent regular tool calls (now including single calls) render as one work card
modeled on the desktop WorkCard: summary header (`summarize_work`: files changed,
commands, reads, searches, +/−, running/failed, duration) over one-line steps with
category icons and session-relative targets; steps expand in place to the shared
tool details. Timestamps are right-aligned in the disabled tone.

- Complete serialized native suite: **184 passed** (81 library, 68 UI/lifetime,
  3 background-process, 29 protocol, 3 Rust-host); new summary unit coverage and
  updated work-card collapse test.
- Strict all-target Clippy with UI tests, formatting and whitespace passed.
- Real windows checked on a headless Hyprland output with the rich-transcript
  fixture in Dark and Light. No live-provider calls or Windows/macOS rendering.

## Land on latest; rounded work-card hover (2026-10-02)

Removed persisted reading positions and the unread banner from both clients:
desktop reverts db0dc488 (open snaps to the bottom again), native drops
`Settings.reading`/`Bookmark` (old preference files still load; the field is
ignored) and window-activation restores, so opening or switching lands on the
latest message. Work-card hover fills now round to the card's corners because
GPUI overflow clipping is rectangular.

- Native serialized suite **184 passed**; strict Clippy passed. Replaced the
  bookmark test with switch-back-lands-on-latest coverage.
- Desktop renderer typecheck passed; renderer Vitest **1936 passed** (206
  files); `chatTailPin` Playwright renderer spec **2 passed**.

## Floating title pill, inset sidebar, tighter chat (2026-10-02)

The full-width ruled header is now a content-sized floating pill (status,
project / title, provider·model chip, icon actions) over a fade, so history
scrolls softly beneath it. The sidebar and collapsed rail are inset rounded
panels on a chat-colored shell. Assistant copy moved from a reserved row above
each message to the hover-revealed timestamp line, and row padding tightened.

- Native serialized suite **184 passed**; strict Clippy and whitespace passed.
- Real windows checked on a headless Hyprland output in Dark, Light and Nord.

## Brand model badges, rounded inline code, one loader (2026-10-02)

Models render with the provider mark from desktop `agentLogos.tsx` (Claude in
brand clay #D97757, OpenAI mark for Codex) and a product name from
`model_display_name` (`claude-opus-5-5` → "Opus 5.5"). `Session.runtime_model`
holds the resolved id from `statusLine.modelDisplay`/`usage.model` and is never
cleared by alias-only or null snapshots; the selection still wins right after a
switch until the runtime reports the new family. Inline code gets rounded,
padded fills with thin-space margins. Sidebar cards put model and folder on one
line (64px rows) and drop the redundant "Working" label; the title pill shows a
static status dot so the composer line owns the only animated loader.

- Native serialized suite **186 passed**; strict Clippy passed.
- Checked in the live release app against the real session (headless capture
  skipped: the headless output would have taken the user's workspace).

## Tables, quotes, orchestration cards, one card per turn (2026-10-02)

Prose-mode Markdown tables (`render_prose_table` in vendored `node.rs`) and
blockquotes follow desktop `markdown.tsx`. Skill/Subagent/Workflow calls use the
work-card shell with their detail inside the card (`tools::card` `extras`).
`group_span(rows, ix, merge_turn)` folds interior assistant notes into the card
when `Settings.merge_turn_tools` is on (cap 48 rows; 12 when off). Nord
`disabled` moved from nord3 0x4c566a (~1.9:1 on chat) to 0x616e88 (~2.8:1).

- Native serialized suite **190 passed** (new: grouping with notes, orchestration
  card shell, merged turn card, quiet-text contrast across themes); strict
  Clippy and rustfmt passed.
- Rich harness fixture now carries a table, blockquote, interior note and a long
  subagent brief.
- No screenshots: the Hyprland headless output took the user's occupied
  workspace 5 both times it was created (even with a workspace-9 rule), so it was
  removed at once and the visual pass was skipped.

## Context meter, settings categories and search (2026-10-02)

`ContextUsage` on `Session` merges `statusLine`/`usage`/`resolvedContextWindow`
(camelCase hub and snake_case claudemon spellings) and `reading()` twins TUI
`derive_stats` (2% drift tolerance, waiting state). `chrome::context_meter`
renders it in the composer toolbar. Settings moved to `src/ui/shell/settings.rs`:
entries are data (section, title, description, keywords, control), so the rail,
category view and search all filter one list. Sidebar child rows fit the 64px
`uniform_list` slot and use the shared `chrome::brand_badge`.

- Native serialized suite **195 passed**; strict Clippy and rustfmt passed.
- GPUI test debug bounds can outlive rows removed by a later frame, so the
  settings UI test asserts presence only; `settings_match` pins filtering.

## Paged conversations and account usage (2026-10-02)

claudemon `/conversation?limit=N` returns the newest N items plus
`window_first_seq` (`ConversationStore::snapshot_window`, replacing
`snapshot_since`); hub `sessions.conversation` validates and forwards `limit`
beside `sinceSeq`. The native controller reads `CONVERSATION_PAGE` (200) items,
widens by a page on `Command::LoadOlder` and re-folds the wider window, which
keeps existing row keys so the scroll anchor holds. Reconciliation and gap
repairs re-read the same window. The first chat row triggers the next page as
it renders (the list overdraws 250px). On a 4,000-item fixture the first read
dropped from 599 KB to 30 KB.

### Cursor paging (2026-11-10)

`Command::LoadOlder` no longer re-reads the wider window. It asks for the page
before the one held (`beforeSeq` = the window's `window_first_seq`, `limit`
200; claudemon `/conversation?before=N`, echoed as `before`) and
`Transcript::prepend_page` folds that page together with the held items
(`Transcript::raw`, kept only while older pages remain and the row budget has
not trimmed) through the same `snapshot_for_transport` path, so row keys, a
tool call split from its result by the seam and the live `seq` all hold. A hub
without the cursor answers with no echo; the controller then pages by window
size as before and stops trying. `conversation_limit` still grows a page per
load, so reconciling reads cover what is on screen. Proof: `model::tests::
an_older_page_folds_across_the_seam_and_keeps_the_live_cursor`, and in
`tests/protocol.rs` `conversations_open_on_the_newest_page_and_page_back_by_cursor`
and `a_hub_without_the_cursor_pages_by_rereading_a_larger_window`. Lib 297 and
protocol 59 passed; `projects_hub` passes serialized.

Usage: `Backend::usage_report` polls `usage.report` on connect and every 60s,
keeping the last reading on failure; `usage::accounts` twins desktop
`usagePacingRows` filtering; the sidebar renders one row per account.

- claudemon: new window unit test + `?limit=` HTTP test; strict Clippy passed.
- hub-rs: `conversation_query` unit test, `limit` validation case in
  `engine_adapter`.
- Native serialized suite **200 passed**; strict Clippy and rustfmt passed.


## UI and UX refresh (2026-10-03)

Baseline `bbe68428`; code at `5302cfc1` (later commits are docs only).
Audited the whole native app against its own design system first. Settings
and New Agent were already polished, and the other screens had drifted from
them.

Findings and what changed:

- **Secondary screens were unfinished.** Changes, Session details, Agent setup,
  Change model and Session history used five different title sizes, a plain
  "Back to chat" text button floating top-right, stacked ghost buttons with no
  primary action, and loading text shown in the warning color. They now share
  `page_view` / `page_header` / `card` / `notice_line` with Settings and
  Projects. Primary actions are filled, End session and Forget are
  error-toned, and Changes is a file list with status chips and a diff panel
  (deletions use `error`, not `warning`).
- **Windows caption collisions.** The app-drawn caption (priority 1) covered
  New Agent's ✕, page actions and the docked file viewer's Copy/Close (the
  known "right preview header clipping"). The modal sheet covered the caption
  buttons. Pages and the docked viewer now start below the caption and have a
  drag strip, and the sheet's backdrop leaves the caption free. Tests:
  `secondary_pages_keep_actions_clear_of_the_caption_and_drag_from_the_top`,
  `file_viewer_controls_stay_clear_of_the_caption` (fails without the fix:
  close at y=27 under a 32px caption).
- **Nord dividers were invisible.** `border` equalled `surface`. Now nord2,
  and `card_dividers_show_on_every_surface` pins it for all themes.
- **Tables.** Inline-code pills in right/center-aligned cells were painted at
  left-aligned positions (GPUI `position_for_index` ignores alignment), and
  narrow chats split short headers mid-word ("Statu/s"). Both are fixed in the
  vendored text code (see `WORKSPACER-PATCHES.md`).
- **Brand consistency.** New Agent and Agent setup used generic Bot/terminal
  icons where the rest of the app shows the Claude/OpenAI marks. Create
  actions now say "agent" (New agent, Start an agent) and lists keep
  "sessions".
- **Responsive.** The Settings category rail shrinks to icons with tooltips
  beside a wide sidebar, and the title stacks above search. At 480px tall,
  Projects drops its explanations so the list keeps its height. History rows
  wrap their actions instead of truncating titles. The New Agent
  missing-folder warning wraps instead of clipping its recovery step.
- **Feedback and keys.** Enter saves the session name. Settings errors show at
  the top instead of below the fold. A shared notice tone keeps "Name saved"
  from reading as a warning. The approval details panel no longer blends into
  its card (`code_block` on `surface`).
- **Launch recency across windows (P3).** A window whose launch failed kept its
  folder, and another window's successful receipt then recorded that folder
  as recently used. Only the launching window records recency now (extended
  `new_session_click_leaves_a_pinned_view_and_creates_the_selected_session`).
- **Parallel UI-test flake: root cause found.** The test zoom (`ZOOM_BITS`)
  and caption preview (`FORCE_CAPTION`) were process-wide, so concurrent GPUI
  tests laid out at another zoom or with caption chrome. Both are per-thread
  in UI-test builds. Parallel `--bin wks-native` went from 4/4 failing runs to
  4/4 passing.

Checks at `5302cfc1` in a scrubbed environment (`env -i`, no `WKS_*` or
provider binaries on `PATH`): `cargo fmt --check`; `cargo clippy --locked
--all-targets --features ui-tests -- -D warnings`; serialized
`cargo test --locked --features ui-tests -- --test-threads=1` (132 + 108 UI
(1 ignored) + 3 + 1 + 37 + 3 pass); 4 parallel UI runs pass;
`cargo build --locked --release --bins`; witness-selected hub-rs
`--test models` passes. Visual: before (debug `bbe68428`) and after (release
`5302cfc1`) captures with private Xvfb, Openbox and lavapipe, using
`native-harness serve --sessions 6 --rich-transcript` and a throwaway
HOME/XDG. Dark, Light and Nord at 1400×900 and 720×480, plus the Windows
caption preview (`WKS_NATIVE_CAPTION=1`). No model or provider ran.

Not done or still open: italics remain upright, because no Inter Italic face is
bundled and the desktop has no source asset (adding one is an asset decision).
"Tooltips above preview" and focus after closing the docked viewer were not
reproduced. No Windows/macOS GPU, real-caption or screen-reader checks.

## Windows caption dragging repair (2026-10-02)

Source and harness evidence establish a cancellation path in the original
`cd7a5028` integration, not just missing geometry:

- The original `Workspace::shell` in `src/ui/shell/navigation.rs` used `track_focus`.
  Pinned GPUI 0.2.2 `src/elements/div.rs:2024-2036` installs an automatic
  mouse-down focus listener that calls `window.prevent_default()`.
- GPUI `src/platform/windows/events.rs:974-982` dispatches the nonclient
  mouse-down through those listeners and returns `Some(0)` when default is
  prevented. That skips the native default processing that starts HTCAPTION
  movement. `events.rs:868-878` already maps Drag to HTCAPTION correctly.
- Original `drag_region` did not occlude, so the focusable shell remained hit.
  `original_non_occluding_drag_is_cancelled_by_shell_focus` reproduces default
  prevention, then proves that occluding the drag hitbox removes it. The flag
  is read through GPUI's public `Window::default_prevented()` after test-platform
  mouse-down dispatch; the private Windows callback is not invoked on Linux.
- Contrary to the first repair's learning, `src/window.rs:775-793` stops its
  reverse hit test at `BlockMouse`, and `window.rs:1133-1146` only considers
  retained IDs for native control areas. Occluding pills/buttons protect their
  bounds. An element ID is not required. `start_window_move` is not a Windows
  fallback in this pinned release.

The repair makes the drag regions themselves occluding, restores the 56px chat
header region behind its occluding title pill, includes expanded-sidebar row
padding, and adds a nonshrinking 40x32px logo grab area to the collapsed rail.
The sidebar remains available on every screen, including New Session. Caption
buttons keep their original native control areas and deferred occluding group.

`app_drawn_caption_drag_surfaces_survive_layouts_and_exclude_controls` covers
720/1000/1600px windows, both sidebar states, all nine screens, and New Session
with minimum/default/maximum preferred sidebar widths (200/304/520px), including
all three at the 720px window minimum where the larger widths are clamped. It
checks positive drag dimensions,
at least 40px beside the expanded controls, usable row padding, title/caption
geometry, no default prevention on drag mouse-down, exclusion of sidebar and
caption buttons and the title pill, no drag below the header, and a working
sidebar toggle. A test-only mouse listener observes the actual Div hitbox;
it does not change propagation/default handling. Forced-caption Linux tests
exercise layout and occlusion, not Windows control callbacks or OS movement.

Final Linux checks (Rust 1.94.1, run from the repository root):

- `cargo test --locked --manifest-path apps/native/Cargo.toml --features ui-tests -- --test-threads=1`:
  **226 passed** (102 library, 86 native binary, 3 background process, 32 protocol,
  3 Rust hub). Serialized because the existing UI suite shares global test state.
- `cargo clippy --locked --manifest-path apps/native/Cargo.toml --all-targets --features ui-tests -- -D warnings`:
  passed.
- `cargo fmt --manifest-path apps/native/Cargo.toml --check` and `git diff --check`:
  passed.
- Rivet `witness.select` and `witness.run` returned empty text for the changed
  Rust files. Selection was unproven; the complete native suite was run instead.

Windows target/toolchain inspection: Rust 1.94.1 has
`x86_64-pc-windows-msvc` installed. The UI-only cross-check
`cargo check --locked --target x86_64-pc-windows-msvc --no-default-features --features ui`
failed in dependency builds because `lib.exe` was unavailable. Retrying with
`CC_x86_64_pc_windows_msvc=clang-cl AR_x86_64_pc_windows_msvc=llvm-lib` progressed
to `ring` but failed because the MSVC CRT header `assert.h` was unavailable.
Neither attempt reached application checking. No Windows runtime was available;
there is no claim of Windows compile or end-to-end success.

Manual Windows acceptance checklist (still required):

1. Build this branch with the Windows MSVC/Visual Studio C++ toolchain and launch
   a separate demo window (`wks-native.exe --demo`), leaving existing app/fleet
   processes alone. Record the built SHA, Windows version, and display scaling.
2. At 720px width and normal/maximized widths, drag the expanded sidebar logo,
   header padding, and blank space around the chat pill. Double-click those
   surfaces to maximize/restore and drag a maximized window to restore/move it.
3. Collapse the sidebar and drag the rail logo. Repeat on Conversation, Projects,
   Settings, Recent, Changes, History, Session, Setup, Model, and New Session.
   Repeat with minimum/default sidebar widths and 100%/150% display scaling.
4. Click sidebar actions, toggle, search, title-pill actions, and minimize/
   maximize/restore/close. Check Snap Layouts on maximize hover, close behavior,
   and return from fullscreen if used. Buttons must not initiate a move.
5. Select transcript text, scroll history, edit/select composer text, and resize
   the sidebar/window. These content interactions must not move the window.
   Check a child conversation's title actions and drag space too.

Integration: at inspection, main was `ca1183e7`; its relevant native source files
had no uncommitted changes. This branch touches the shared `ui.rs`, `chrome.rs`,
`sidebar.rs`, validation notes and Rivet learnings, so recheck overlap before
integration. Main was read only; no merge, push, application restart, or fleet
mutation was performed.

## Wide Markdown tables scroll instead of clipping (2026-10-03)

Review of acb28484 (P2): the whole-word column minimums in `render_prose_table`
could add up to more than the available width. The frame hid the overflow, so
at 720×480 the fourth column of an ordinary table (Component / Implementation /
Validation / Observation) was at x666–778.5, past the window and unreachable.

UX choice (desktop parity, `overflow-x: auto`): a table whose whole-word
minimums fit fills the width and wraps between words, with no scroll
affordance. A table whose minimums cannot fit (many columns, narrow chat or
preview, large interface size) keeps them and scrolls sideways inside its fixed
frame. Words are not broken and columns are not clipped. Scrolling uses the
trackpad, Shift+wheel, an always-visible draggable scrollbar strip under the
rows, or Left/Right after clicking or tabbing to the table. The table is a tab
stop only while it scrolls, and a plain vertical wheel still scrolls the page.
Minimums are now shaped in the cell's own font: semibold header, bold/italic
marks, and monospace code with its thin-space margins. They are capped at 12em,
so URLs and long tokens still wrap inside their column; that is the only
remaining mid-word break. Chat and the Markdown file preview share this
renderer (sheet, docked and popped-out window).

- New UI tests: narrow chat at 720 (selector-free geometry that fails on
  acb28484 with the review's x666–778.5 cell; wheel, keyboard, Tab and
  scrollbar drag to the last column; vertical wheel leaves the table alone),
  tables that fit, 2/3/5/6/8 columns with URLs, inline code, a 38-character
  word and left/center/right alignment, inline code at column minimum (fails
  without the margin fix), two tables with independent scroll, a larger
  interface size, and the Markdown preview as a sheet, docked, and a 420px
  popped-out window. Each column must be seen whole inside the viewport, and
  header cells stay one line.
- Native serialized suite **291 passed, 1 ignored** (132 library, 115 UI,
  3 background, 1 project, 37 protocol, 3 Rust hub) on 6ee3cfea; parallel UI
  binary 115 passed, 1 ignored; strict Clippy, rustfmt and `git diff --check`
  passed. Rustfmt on the vendored `node.rs` reports only three older hunks.
- Private Xvfb/Openbox/lavapipe captures at 720×480 (chat, caption preview,
  sidebar docked), the 720 preview sheet, the 1400×800 docked preview and a
  520×480 popped-out preview. They used a temporary harness copy serving the
  table and a Markdown file; production source was unchanged. Linux only: no
  Windows/macOS, hardware GPU or screen-reader verification.

## Visual pass: tables, quotes, orchestration cards, merged turns (2026-10-03)

The 2026-10-02 follow-up pass had no screenshots. Captured the release build
against `native-harness serve --sessions 3 --turns 0 --rich-transcript` under
private Xvfb + lavapipe (`WAYLAND_DISPLAY` unset, or GPUI opens on the host
compositor): Dark/Light/Nord at 1400 wide, Dark at 720, Dark scrolled back, and
Dark with `merge_turn_tools` (seeded with the new `smoke.py --setting KEY=JSON`).

Fine as built: tables (stripes, header, right alignment, inline code in cells),
blockquote rail, Skill/Spawn/subagent work-card shells and the folded dispatch
brief, the merged turn card (Read, Edit, note and search under one "3 steps"
header), and approval-button contrast in Nord. Fixed from the captures:

- Response-card actions were full-width borderless buttons stacked with large
  gaps, reading as plain text. They are now a wrapping footer row under a rule
  of outlined buttons with the desktop's Lucide icons (`assets/icons/lucide/`)
  and the desktop's effect tooltips.
- Durations over an hour read "3882m 11s"; `duration_label` now gives "64h 42m".
- At 720 the orchestration card title (`flex_shrink_0`, 320px cap) pushed the
  status badge off the card ("Runnin"); the title now shrinks first.
- Scrolled back, history showed through the gaps between the approval card,
  composer and hint line. The dock has a chat-colored backdrop that fades over
  the 12px above it (inside the transcript's dock padding).

- Native serialized suite **291 passed, 1 ignored**; strict Clippy and rustfmt passed.
- Captures: [dock + card actions](docs/ui-visual-pass-dock-card-actions.png),
  [720 wide](docs/ui-visual-pass-narrow.png).

The three items left open here were fixed the same day (next section).

## Ellipsis, italics and 0.9em inline code (2026-10-03)

- **Ellipsis: GPUI 0.2.2 bugs, now patched in `vendor/gpui`** (see its
  `WORKSPACER-PATCHES.md`). `TextLayout` reused any cached size for unwrapped
  text, so `truncate()` text measured unconstrained never re-measured when flex
  shrank it: clipped, never "…". Turning wrapping on (a one-line clamp) to
  dodge the cache collapsed non-growing `min_w_0` boxes (history titles and
  paths vanished) and exposed a second bug: `truncate_line` rewrote the shared
  runs, so a later pass bolded only "Nat" of "Native client experiment". The
  patch keys the cache on truncation width and clones runs per measurement;
  every existing `truncate()` call now ellipsizes. CI path filters include
  `vendor/gpui/**`.
- **Italics:** Inter Italic and Bold Italic are static instances of the official
  Inter 4.1 `InterVariable-Italic.ttf` (same version and OFL license as the
  bundled variable font); `prepare-fonts.sh` downloads it checksum-pinned and
  reproduces both files exactly. Blockquotes and `*emphasis*` are now italic.
- **Inline code at 0.9em:** "JetBrains Mono Inline" is JetBrains Mono with
  outlines and advances scaled to 90% inside the same em and line metrics, so
  it sits on the prose baseline smaller. Vendored gpui-component gained
  `TextViewStyle::inline_code_family` (inline spans and table-width
  measurement); native sets it only while the code font is the bundled
  JetBrains Mono, and hides the face from the font pickers.

- New tests: `truncated_text_ellipsizes_at_its_flex_width_and_recovers` (fails
  on upstream 0.2.2: "narrow title was clipped, not ellipsized"),
  `html_card_actions_are_a_compact_wrapping_row`,
  `inline_code_face_follows_bundled_mono_and_stays_out_of_pickers`.
- Native serialized suite **294 passed, 1 ignored**; strict Clippy and rustfmt passed.
- Release-build captures, Dark/Light/Nord and 720 chat + history:
  [themes](docs/ui-visual-pass-themes.png), [truncation](docs/ui-visual-pass-truncation.png).
  The run-cloning fix has no unit test (the test text system ignores fonts);
  the captures show the bold run intact.

Noticed, not changed: at 720×600 the sidebar's last session row draws under
the usage meters. Linux only: no Windows/macOS, hardware GPU or screen reader.

## Editor, file explorer, agent terminals and Git-style review (2026-10-05)

- **Editor.** The file viewer's source is editable and saves through the hub:
  `file-save` reads the file first and writes only if it still equals what the
  editor loaded, then reads it back. Not atomic: a writer between the compare
  and the write is overwritten without notice (the read-back sees our text);
  a hub-side compare-and-write with a lock would be needed for that. Conflicts offer Overwrite / Reload from
  disk / Keep editing. Unsaved edits are guarded on explorer/Back/document
  navigation, an incoming chat link (deferred until answered), ✕/Esc/backdrop
  and main-window close (`on_window_should_close` →
  `Workspace::confirm_window_close`); Pop out and Dock carry edits and an
  in-flight save. Quit is explicit and does not ask.
- **Explorer.** Lazy `fs.listEntries` tree in the editor (docked, sheet and
  popped-out window) and in the review. Hub `fs.listEntries` gained an
  additive `includeIgnored` option and echoes it; `.git` stays omitted.
  "Git-ignored files are hidden" is shown until Show ignored.
- **Terminal.** One hub-owned shell per agent (`terminals.create` in the
  agent's cwd, `sessions.attachTerminal` / keepalive / input / resize,
  `pty.bytes.<id>`), rendered by a `vt100` emulator in a panel under the chat
  or its own window. Keys go to the shell ahead of every binding (keystroke
  interceptor). Shell rows are filtered out of the session list; the agent →
  shell pairing is remembered per hub. Hub `toggle-terminal` / `new-terminal`
  UI actions drive it; `facade.openTerminal` commands are still not run.
- **Review.** Changes is a Git-style diff (old/new gutters, hunks, tints,
  sideways scrolling) with Changed / Files on the right. `git.status` now
  reports the work-tree `root` (older hubs: the session cwd).

Evidence (Linux, this worktree, serialized UI tests):

- Native `cargo test --locked --features ui-tests -- --test-threads=1`: lib 144,
  GPUI/bin 124 (1 ignored), protocol 37, rust_hub 4, projects_hub 1,
  background_process 3 — all passed. `--no-default-features`: 142 + 37 passed.
  Strict Clippy (`--all-targets --features ui-tests -D warnings`) and rustfmt
  passed.
- New GPUI tests: `editor_saves_through_the_hub_and_never_drops_unsaved_edits`,
  `editor_explorer_lists_the_session_folder_and_opens_files`,
  `review_shows_git_diffs_beside_a_right_hand_file_explorer`,
  `agent_terminal_takes_keys_and_follows_the_selected_agent` (includes pop
  out / dock), `unsaved_edits_move_with_the_editor_into_its_own_window`.
  Three existing viewer tests were updated from "read-only" to the editable
  contract (keys still never reach the workspace underneath).
- Real embedded hub, no model provider:
  `editor_explorer_and_agent_terminal_round_trip_through_the_owned_hub` runs a
  real login shell in the project folder (`echo`/`pwd` output), hides and
  re-attaches to the same shell with its output replayed, confirms the shell
  never appears in sessions, restarts it, verifies a save, refuses a stale
  save (file untouched), forces an overwrite, and lists with/without ignored
  entries.
- hub-rs: `services::files` 5, `tests/git.rs` 8 (new `root` assertion), and
  witness-selected `tests/files.rs` 8, `tests/snapshots.rs` 10,
  `tests/models.rs` 6, federation routing 2 — passed. hub-rs strict Clippy
  fails on ~200 findings that predate this change (none on the changed lines).
- Debug-build captures under private Xvfb against `native-harness serve`
  (whose fixture now answers `fs.listEntries`, `fs.write` in memory and an
  echo-only fake shell that runs nothing):
  [editor, unsaved](docs/ui-editor-unsaved.png),
  [unsaved-changes guard](docs/ui-editor-guard.png),
  [review diff](docs/ui-review-diff.png),
  [review files + editor](docs/ui-review-files.png),
  [terminal panel](docs/ui-terminal-panel.png),
  [terminal window](docs/ui-terminal-window.png).

Not covered: Windows/macOS rendering and ConPTY shells, hardware GPU, a
remote (TLS) hub, IME composition in the terminal, mouse selection/reporting
in the terminal, and the Quit shortcut over unsaved edits.

## Omarchy themes, readable selection, fleet wake cards (2026-10-05)

Items #1, #4, #13, #14, #15, #16, #19, #20 and #21 from the native feedback
round, on worktree branch `wks/native-themes-visuals-usage`.

- **Selection (#1):** vendored gpui-component `Inline::paint` painted the
  selection quads after the text, and native used the opaque row highlight as
  `theme.selection`, so selected chat/Markdown text (chat, viewer sheet/dock
  and popped-out viewer share `Inline`) vanished. Selection now paints under
  the glyphs (patch noted in `vendor/gpui-component/WORKSPACER-PATCHES.md`),
  and every palette has a translucent `selection` token. Tests composite it
  over chat, code, user and card surfaces and require 4.5:1 text; syntax
  tokens must stay ≥3:1 when selected in the new themes.
- **Themes (#16):** Tokyo Night, Catppuccin Mocha/Latte, Gruvbox and
  Everforest from Omarchy `colors.toml` (read only), with syntax sets in their
  editor conventions, `Appearance::is_dark()` for the light palettes, a
  wrapping eight-tile picker, `t` cycling and persistence. New themes meet
  7:1 text, 4.5:1 prose and primary labels, 3:1 tones; the three pre-existing
  palette shortfalls (Dark primary label 3.68, Light success on base 3.00,
  Nord error on cards 2.46) are pinned as named exceptions, unchanged.
- **Fleet wakes (#20):** the parser ports desktop `ENTRY_RE` and passes every
  case in `contracts/fleet-message-cases.json`. Wakes render as worker cards:
  tone rail and kind overline, titled with the worker's name (or "N
  sessions") instead of "You", live status (Needs approval → Resolved),
  model/folder/short-ID metadata, Open (direct workers only, rechecked on
  click), draft-preserving Reply, Last reply and Original wake disclosures.
- **Nesting (#19):** project filter and search now match whole lineages, so
  workers in `~/.workspacer/worktrees/...` stay under a manager whose checkout
  is the open project (the reported "SESSIONS 1").
- **Usage (#14):** logins without a reading are listed (Sign in again /
  Refresh failed / No reading yet, with the hub's reason); a failed
  `usage.report` with nothing cached shows "Usage unavailable".
- **#13** context window is an even segmented control (Default no longer
  removes 1M); **#4** the requested-session notice is a themed card with icon
  actions; **#15** no Connected label/dot while healthy; **#21** timestamp
  footers keep 6px above / 8px below and share the right edge on tool cards.

Checks (`CARGO_BUILD_JOBS=4`): `cargo fmt --check`, strict Clippy and the
serialized suite (`--test-threads=1`) passed: **313 passed, 1 ignored**
(139 library, 130 UI, 3 background, 1 project, 37 protocol, 3 Rust hub). New GPUI tests cover each item. GPUI never clears `debug_bounds`
between frames, so disappearance is asserted on state, not bounds.

Private Xvfb + lavapipe captures (debug build, fixture harness with two wakes,
a 1M selection and a sign-in-needed login): [themes](docs/ui-omarchy-themes-dark.png),
[Latte/Nord/Light/Dark](docs/ui-omarchy-themes-latte-baseline.png),
[selection](docs/ui-selection-readable.png), [wake cards](docs/ui-fleet-wake-cards.png),
[context window](docs/ui-context-window-segmented.png),
[usage](docs/ui-usage-unmeasured.png), [theme picker](docs/ui-theme-picker.png).
Not captured: the request notice (needs a hub UI request; covered by a GPUI
geometry test). Linux only: no Windows/macOS, hardware GPU or live provider.

## Independent 21-item integration validation (2026-10-05)

**PASS with documented limits.** Implementation `2e8bfa09` combines controls
`c929bce8`, editor `c4352a85`, and the exact finalized themes `cfc6014a`.
No push or release was performed; the parent owns nightly publication and its
release gates. Full per-item source/test/real-window evidence and limitations:
[validation matrix](../../.workspacer/reports/native-feedback-validation.json).

Integration corrected the earlier editor limitations recorded above: saves now
call the distinct host `fs.compareWrite`, comparing under an OS advisory lock
shared with ordinary `fs.write`; stale saves are refused and older hubs cannot
silently ignore the precondition. Native readback remains. Both Quit shortcuts
share the unsaved main-window guard, including a popped-out editor. This is
coordination among participating writers, not an atomic CAS against programs
that ignore advisory locks or replace the file's inode.

A combined-theme interaction defect was also fixed: the terminal popout kept
its old palette when the main terminal panel was hidden. Theme/typography
changes now update terminal views and explicitly refresh that window. The
regression cycles all eight themes after popping out; an actual Tokyo Night →
Catppuccin Latte switch was inspected. The real owned-hub test now executes
commands in two independent shells/cwds, in addition to detach/replay/restart.

Independent checks (four Cargo jobs maximum, serialized GPUI tests, full logs
and real exit statuses preserved under `.workspacer/reports/native-feedback-logs`):

- Complete final native suite: **342 passed, 1 ignored** (152 lib, 142 UI,
  3 background, 3 shared-project/settings, 38 protocol, 4 real Rust-hub tests).
- Native strict Clippy (`--all-targets --features ui-tests -- -D warnings`),
  builds, native/hub/claudemon rustfmt, and diff whitespace checks passed.
- Shared hub: files 10, Git 8, agent spawn 17, models 6, snapshots 10,
  internal filesystem 5, federation-routing 2 passed.
- Codex driver tests: **69 passed, 1 ignored** with a fake app-server; active
  and early-held interrupts name the turn and end it. No paid model calls.
- Shared-hub strict Clippy still reports **245 baseline findings**; no broad
  cleanup was attempted. The findings in `files.rs` are unchanged older tests,
  not the new save operation. Native strict Clippy is clean.
- Parent-requested baseline claudemon formatting repair is `89b2a22a`.

Actual Linux windows ran under owned Xvfb `:96`, lavapipe, and fixture port
`18037`, with a throwaway HOME and XDG directories. All eight themes were
captured across chat, fleet cards and terminal; narrow layouts were inspected
at 760×640. Interaction evidence includes model/effort queued feedback, project
identity, another-agent form, clipboard thumbnail/removal, Enter/Shift+Enter,
child-access toggle, source editing/save, main/popout Quit guards, right-hand
Git/files views, terminal cwd/replay/popout, and fleet Open/Reply preserving a
draft. The missing-session card was driven by a real fixture bus event; Copy
request copied its full JSON and Dismiss removed it.

| Items | Source and automated evidence | Actual window evidence |
|---|---|---|
| #1 | Selection-before-glyph paint; all-palette contrast/syntax tests | Chat selection and editor selection remained readable |
| #2–3 | Host lock/CAS regression, old-hub refusal, dirty navigation and real-hub save | Edit, save, project tree, editor window, main/popout Quit guards |
| #4 | Notice geometry/action regression | Missing-session bus request, Copy request, Dismiss |
| #5 | Terminal key-routing, eight-theme popout, two real shells and replay | Distinct agent cwd, panel/window, retained output and live theme switch |
| #6 | Toolbar source review; full native regressions | No chat refresh; targeted refresh controls retained |
| #7 | Diff/tree GPUI, real Git/root/path tests | Changed/Files toggle with explorer on the right |
| #8 | Native control protocol plus real Codex driver/fake server | Native Codex Interrupt clicked; end-of-turn proof is the driver test |
| #9 | Thumbnail/receipt/failure and clipboard encoding tests | X11 image paste, thumbnail and removal |
| #10 | Model/effort selection, refusal and stale catalog tests | Title picker, supported effort options, queued result |
| #11–12 | Multi-agent project and real shared identity/icon tests | Another-agent form; saved name/icon reflected in sidebar |
| #13 | Segmented-control geometry regression | Default retains 1M, also at narrow width |
| #14–15 | Unknown-account/error and footer regressions | Claude, unavailable Claude profile, Codex; no healthy Connected label |
| #16 | Five read-only Omarchy palette references, eight-theme tests | All eight themes, scrolling picker, source/terminal popouts |
| #17–18 | Composer focus/IME guard, shared setting and local-child scope tests | Enter/newline, persisted hint, off→on child setting |
| #19 | Worktree lineage/project/search regression | Project-filtered parent retains child with a different cwd |
| #20–21 | Shared wake cases, guarded actions and timestamp bounds | Named cards/status, draft-preserving reply, Open, narrow spacing |

Selected independent captures: [chat selection](docs/ui-integration-tokyo-selection-drag.png),
[editor Quit guard](docs/ui-integration-editor-popout-quit.png),
[terminal after theme change](docs/ui-integration-terminal-popout-latte-confirmed.png),
[unavailable notice](docs/ui-integration-unavailable-notice.png),
[narrow model controls](docs/ui-integration-model-narrow.png),
[narrow fleet cards](docs/ui-integration-fleet-narrow-final.png).

Limits: no Windows/macOS, hardware GPU, screen reader, real TLS host or paid
provider run. The visual terminal is explicitly echo-only; real shell behavior
comes from the isolated owned-hub test. Terminal IME and mouse selection/reporting
remain unimplemented. Existing named Dark/Light/Nord contrast exceptions remain.
The desktop compatibility commit `b06d652c` is retained and source-reviewed;
its TS tests were not rerun because this checkout has no `node_modules`.
The full evidence archive is `.workspacer/reports/native-feedback-evidence.tar.gz`;
retain it before deleting this integration worktree.

## New Agent footer panel (#22, 2026-10-05)

Cause: `render_new_session` (`src/ui/launch/mod.rs`) drew the sticky footer as a
full-bleed strip in `p.base` with only a top hairline. The shell paints the page
in `p.chat`, so the footer was a differently colored, square band flush with the
window's bottom and right edges, under rounded `p.surface` cards and beside the
inset rounded sidebar. Fix: the footer is now the shared `chrome::card` surface
(`panel_radius`, `surface`, `border`) with the composer's `floating_shadow`,
inside a wrapper that uses the form's own gutters (20px, or 12px in short
windows), so its edges line up with the cards above. Content, Start/Continue,
access/model readback, the error card, the keyboard shortcut and focus behavior
are unchanged; the footer is still a flex sibling of the scroll area.

`launch_footer_is_an_inset_panel_aligned_with_the_form` checks all eight themes
at 720×480, 1000×700 and 1400×900: the panel is inset by the gutter, aligned with
the form column, holds the status and Start on one row, stays fixed while the
form scrolls, and Start still creates exactly one launch. It fails against the
old strip styling. Full native suite: 343 passed, 1 ignored; strict Clippy and
rustfmt clean (four Cargo jobs, `--test-threads=1`).

Real windows: private Xvfb `:122`, lavapipe, `native-harness serve` on port
18122, throwaway HOME/XDG, debug build. Before:
[dark](docs/ui-launch-footer-before-dark.png). After:
[dark](docs/ui-launch-footer-after-dark.png),
[Catppuccin Latte 760×560](docs/ui-launch-footer-after-latte-narrow.png),
[Gruvbox short 900×500](docs/ui-launch-footer-after-gruvbox-short.png),
[all eight themes](docs/ui-launch-footer-all-themes.png). 720×480 was also
inspected. Limits: the long-error and busy states were checked only by GPUI
geometry tests, not captured. The `Ctrl Enter` keycap uses `p.surface`, so on
the panel it reads as plain mono text, as it already does in the chat composer.
No Windows/macOS or hardware-GPU capture.


## Windows update hand-off (#23, 2026-10-05)

Reported: on Windows, **Install and restart** closed the app; no update and no
relaunch followed. Source and official documentation exposed failure modes;
the user's Windows failure was not reproduced locally. The old hand-off quit once `spawn()` returned.
It never learned whether the helper ran:

- The helper used `DETACHED_PROCESS | CREATE_NO_WINDOW`. Windows ignores
  `CREATE_NO_WINDOW` alongside `DETACHED_PROCESS`. That interaction alone is
  not a root-cause proof; neither configuration requires an interactive console
  (Microsoft *Process Creation Flags*).
- The helper inherited the app's job object. A kill-on-close job ends it with the app
  (*Nested Jobs*: children join the parent's job chain unless they break away).
- The script set `$ErrorActionPreference='SilentlyContinue'`. It ignored the
  installer exit code and relaunched unconditionally. An error left no trace.
- The failure notice went to `extras.notice`, which the About card never
  renders. The quit also bypassed the unsaved-editor guard.

The fix in `src/shell/updates.rs`, `src/shell/update_helper.ps1` and `src/ui/shell/updater.rs`:

- The script is constant text. A JSON plan supplies every value through
  `WKS_UPDATE_PLAN`.
- The helper starts with `CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP`, plus
  `CREATE_BREAKAWAY_FROM_JOB`. Independent review removed the unsafe retry
  inside the inherited job: access-denied now keeps the app open.
- It runs from the absolute System32 `powershell.exe`, not through `PATH`.
- The app quits only after the helper records `waiting`. It quits through the
  unsaved-editor guard. A helper that never becomes ready keeps the app open and
  shows the reason.
- The helper holds a process handle and waits for the app to exit. It refuses
  to install while anything runs from the install folder.
- It runs `/S /D=<install folder>`, requires exit code 0 and the expected
  `build-stamp.json` version, and relaunches with the original arguments and
  working directory. On failure, it relaunches the installed executable once
  the installer is no longer running; this is not a rollback guarantee.
- `last-update.{json,log}` records every step. The next launch reports the result
  on the About card.

The NSIS source (`script.cpp`) defaults a silent file-write error to Ignore.
`installer.nsi` turns the resulting error flag into exit code 1, but the
installer may already have replaced earlier files. The busy-folder check
therefore runs before the installer, and the exit code acts as a backstop.

Evidence, kept separate by kind:

- **Linux, executed:** `cargo test --features ui-tests -- --test-threads=1`
  passed all native suites. The updater coverage includes:
  - a round trip of the relaunch command line through the C runtime splitting rules
  - a check that the plan carries every value and the script carries none (including `’` paths)
  - outcome reporting and the stopped-helper report
  - the non-Windows refusal
  - the GPUI hand-off test: unsaved edits block it, a never-ready helper keeps the app open, a retry reuses the verified download, and a waiting helper is never started twice
- **Worker-only scratch checks, not integration evidence:** the original
  worker reported Windows-target and stub-dependency checks. These do not
  establish that the current production fixture builds or runs on Windows.
- **Windows, runs in existing CI only** (`native-client` windows-latest and
  `rust-native-preview` `cargo test` steps): `tests/windows_update_handoff.rs`
  uses copies of its own executable as the app, the installer and a busy
  process. These cases are intended to verify the production helper in real
  Windows PowerShell; no Windows execution is claimed locally:
  - wait, then install, then relaunch, even when the app's kill-on-close job is closed
  - installer failure (exit code 2) and a wrong installed version
  - a busy install folder
  - a missing or never-ready helper
  - a job that forbids breakaway, refused before readiness so the UI stays open
- **Windows, runs in existing CI only:** `scripts/test-windows-installer.ps1`
  holds a payload file locked. The real silent NSIS installer must then exit
  non-zero.

Not covered: Defender or AppLocker/Constrained Language policy on user machines, and
a real GUI app updating itself end to end. A build that already has the old
hand-off still runs that old code, so its users must install this fix
manually once.

### Independent updater integration review

The Linux review of `007fda43` found and corrected additional lifecycle gaps:

- A helper denied job breakaway now refuses the handoff; it never retries inside
  a job that may kill it when the app exits. Unacknowledged helpers are stopped
  and reaped on every startup-error path.
- Readiness retains a process handle and nonce-bound state probe. Repeated clicks
  cannot start a competing helper based on elapsed time. An update-specific
  unsaved-edits continuation rechecks readiness after Save/Discard; stale or dead
  helpers keep the app open. A deleted temporary installer clears the cache and
  offers a fresh download.
- Per-attempt JSON plans avoid races over a shared plan filename. A named helper
  mutex serializes the update-state owner; a timed-out installer retains that
  lease until it actually exits. Relaunch failure is recorded as failure, and
  waiting-state expiry respects the full app-exit timeout.
- The Windows fake installer now reads the raw `/D=` remainder like NSIS instead
  of incorrectly splitting the space-containing directory as CRT argv. Its
  successful-job case also attempts a second handoff and requires refusal without
  damaging the first receipt.
- Both native CI workflows serialize native tests and explicitly require the
  Windows fixture's `6 passed, 0 failed, 0 filtered out` output. The preview and
  release installer smoke still execute the locked-payload-file scenario.

Executed locally: full serialized native suite **347 passed, 1 ignored**;
strict native Clippy and formatting passed. Node payload tests **4 passed,
2 NSIS-dependent cases skipped**. PowerShell 7.6.6 on Linux parsed the helper
and installer smoke without executing them. This is syntax evidence only,
not Windows PowerShell 5.1/process/job/installer evidence. Workflow YAML parsed
and explicit six-case/serialization gates were checked. Doc-drift passed;
curated Rivet validation has 66 pre-existing retired-Go reference errors, with
no curated context document changed by this integration.

**Windows runtime validation remains required before release:** the six helper
scenarios and real installer locked-file smoke must pass on the candidate SHA.
No real installation, release or production-session mutation was performed.
The portable PowerShell parser and raw logs are confined to this worktree under
`.workspacer/reports/native-update-tools` and `native-update-logs`.

## Question picker card (#24, 2026-10-05)

Cause: `render_questions` (`src/ui/shell/features.rs`) drew pending AskUserQuestion
sets as loose content in the composer dock: no surface, the question in the
warning color, options as wrapped chips with no number/checkbox or chosen
mark, no question count, and the whole set (Send included) inside a 240px
(120px short) inner scroll. With the three-question fixture at 1000×700 the
third option was cut mid-row and the other two questions and Send were only
reachable by scrolling. Ctrl/Cmd+Enter in an answer field matched the
composer's `Workspace > Input` binding and sent the composer draft as a chat
message; Enter did nothing.

Fix: one themed card (`surface`, `border`, `panel_radius`, floating shadow)
with a header (Needs your input · N questions, k of N answered), a scrolling
question list (gpui-component scrollbar) and a fixed footer (hint, keycap or
error/sent status, primary Send). In windows under 620px tall, Send and
progress share the header row. Each question has an overline (n of N ·
header · Choose one/any, Answered mark), the question in text color, option
rows with a number or checkbox badge, label and description, and its typed
answer field. The dock may use 70% of the window while questions are pending.
Keys: `SubmitAnswers` (Ctrl/Cmd+Enter) and `AnswerEnter` (Enter) are bound in
`QuestionPicker` contexts after the composer bindings so they win at equal
depth; Enter is consumed (it would otherwise fall through as text into the
next field after focus moves). Explicit option focus handles let focus moves
scroll the focused row into view. Answer routing (`Action::Answers`, literal
labels, `answerKinds` text), question identity reset and the composer
fallback are unchanged. Approval UI is untouched.

Tests (GPUI): `question_picker_answers_by_click_and_keyboard_without_touching_the_draft`
(busy rows inert; no send while unanswered, including Ctrl+Enter, which fails
with the new bindings removed; Enter advances; single choice replaces; Space,
digits and Down on multiple choice; offline Ctrl+Enter refused; one exact
`Answers` send; draft kept; read-only after acceptance; Edit; reset on a new
set), `single_question_needs_an_explicit_send_and_keeps_typed_numbers_literal`,
and `question_picker_keeps_send_reachable_in_every_theme_and_window` (all
eight themes at 720×480, 760×520, 1000×700, 1400×900: card above the
composer, Send inside it and outside the list, first question visible; a
focused off-screen answer scrolls into view). Full native suite (`cargo test
--locked --features ui-tests --no-fail-fast -- --test-threads=1`, four jobs):
346 passed, 1 ignored. Strict Clippy, rustfmt and `git diff --check` clean.

Real windows: private Xvfb `:127`, lavapipe, throwaway HOME/XDG, debug build,
`native-harness serve --pending-questions` on 18127 (new flag: mixed,
two-option and free-text sets; each `sessions.answer` printed to stderr and the
set resolved). `smoke.py --session` opens a fixture session. Keyboard run
(click, Tab, Space, 3, Tab, typed text, Ctrl+Enter) logged exactly one
`{"answers":["Stop-the-world","cargo test, rustfmt --check","Ship it, 2"],"answerKinds":["text","text","text"]}`;
nothing was logged before Ctrl+Enter, and the card cleared on resolution.
Before: [mixed dark](docs/ui-question-picker-before-multi-dark.png),
[short](docs/ui-question-picker-before-multi-narrow-short-dark.png),
[free text light](docs/ui-question-picker-before-freeform-light.png). After:
[mixed dark](docs/ui-question-picker-after-multi-dark.png),
[mixed light](docs/ui-question-picker-after-multi-light.png),
[single dark](docs/ui-question-picker-after-single-dark.png),
[single light](docs/ui-question-picker-after-single-light.png),
[free text](docs/ui-question-picker-after-freeform-dark.png),
[keyboard focus](docs/ui-question-picker-after-multi-keyboard-dark.png),
[ready](docs/ui-question-picker-after-multi-ready-dark.png),
[760×640 light](docs/ui-question-picker-after-multi-narrow-light.png),
[760×640 single](docs/ui-question-picker-after-single-narrow-dark.png),
[760×520](docs/ui-question-picker-after-multi-short-dark.png),
[720×480 Latte](docs/ui-question-picker-after-multi-min-latte.png),
[all eight themes](docs/ui-question-picker-after-all-themes.png).

Limits: the fixture resolves immediately, so the sent/waiting and error
states were checked only by GPUI tests, not captured. In 720×480 and
760×520 windows about one option row is visible at a time (it scrolls; Send
stays visible). The scrollbar appears on hover/scroll only. Questions are
answered all at once, not stepped like the desktop picker; there is no
Decline. No Windows/macOS, hardware GPU, screen reader or real provider run.


### Independent combined #23/#24 verification

After merging exact updater `007fda43` and question picker `4ca32e76`, independent
review also fixed a picker receipt race: an old same-session answer acknowledgement
could mark a new question set read-only. The submitted signature and literal
answers now fence acknowledgement/error state, and a local pending gate prevents
multiple submissions before the asynchronous busy frame. A regression replaces
questions and delivers the old receipt in one update.

Combined Linux suite: **351 passed, 1 ignored**; the Windows-only handoff target
explicitly reported a platform skip. Combined strict native Clippy and formatting
passed. A fresh private Xvfb/fixture run sent exactly one `sessions.answer` with
`["Online backfill", "Clippy, strict", "2"]`, every `answerKinds` entry `text`,
and preserved `KEEP_INTEGRATION_DRAFT`. The 720×480 Latte card kept Send visible.
[Ready](docs/ui-integration-question-ready.png),
[answered with draft retained](docs/ui-integration-question-answered.png),
[minimum Latte window](docs/ui-integration-question-latte-minimum.png).

The full source findings, limits, logs and Windows gates are in
[the combined review](../../.workspacer/reports/native-update-review.json).
This is ready for the parent's Windows CI run, **not a Windows release pass**.
The six real Windows helper scenarios and NSIS locked-file smoke remain required.
No production app/state, provider session, release or #25 work was changed.

## Automatic session titles (#25, 2026-10-05)

Native sessions started without a name are now named after their first
exchange, like desktop agents, by the **owning hub**. Native sends
`autoTitle: true` on `launch.spawn` only when no label was typed. hub-rs records
`autoTitle: {state: pending, prompt}` in the launch journal
(`spawn_plan::resolve`; the prompt stays private, never in snapshots). The
sessions service offers each published row to a bounded titler
(`services/sessions/titles.rs`, 4 at a time, waiting offers kept). At the first
turn boundary with an assistant reply (or a stop), it calls the shared
`provider_utilities` generator and commits the outcome only for that launch
generation, only while still pending and unlabelled
(`Lifecycle::note_auto_title`). Display precedence is launch label > the user's
cwd rename > automatic title, both for snapshots (`snapshots::with_auto_title`)
and `sessions.recent`. Native's device-saved names still win over all of these
in this client. Resume carries the recorded title. Peer rows are never
re-labelled: a remote session is titled by its own hub.

Configuration is the existing shared `agents.autoTitle` plus one new field,
`provider` ('' = each agent's own harness, the default). The model is
`models[harness]`, used exactly: the hub no longer swaps an explicit choice for
a "servable" one, and desktop's titler now does the same (`resolveTitleTarget`,
`titleModelFor(…, explicit)`). A rejected or failed call records
`state: fallback` with its `reason` and shows the first line of the request; it
is never reported as a model title. Off leaves launches pending, so turning
titles back on names them at the next turn boundary from the original request.
Desktop Settings → Session gained the matching **Title with** row.

Native Settings → Agents: **Name sessions automatically** (switch) and
**Title model** (Agent's own / Claude / Codex, a "Model for" chip while
unpinned, and a dropdown of that harness's live catalog with a configured ID it
does not list shown, never substituted). Each change writes one field,
verified on readback; a refused write keeps the last confirmed state.

Tests (no paid model; fake CLIs and fake generator):
- hub-rs `tests/auto_titles.rs`: real bus + embedded engine, fake Claude
  stream agent, fake `codex exec` titler. Covers pinned Codex with an exact
  `--model`, prompt from the user's request + first reply, `sessions.snapshot`
  carrying the label, no re-title on later turns, a labelled launch never
  called, a rejected model kept as `fallback/unsupported`, off-then-on titled
  from the original request, history names, and the journal across a restart.
  Run 5 extra times: 5/5 pass.
- hub-rs `tests/agent_lifecycle.rs`: opt-in only without a label, non-boolean
  refused, stale generation and duplicate commits dropped, label precedence,
  reopen persistence. Lib tests cover `title_target` resolution, `suggest`
  routing/fallback reasons and the legacy RPC honouring `provider`/off.
- native `tests/auto_titles_hub.rs`: native controller + real Rust host + fake
  CLIs; the unnamed launch's title reaches `view.sessions` and History.
  `tests/projects_hub.rs` round-trips the settings through the real hub config;
  `tests/protocol.rs` pins the `autoTitle` launch flag and a late label;
  GPUI tests cover the settings controls, catalog dropdown and a refused save,
  plus a saved name outranking a late hub title.
- desktop: titler/roleModels/settings tests for `provider` and exact models;
  spawn-key/support registries and the bus publication guard updated for the
  new key and republish site.

Full runs (four Cargo jobs, GPUI `--test-threads=1`, logs kept):
native 350 passed, 1 ignored, Clippy `-D warnings` and rustfmt clean.
hub-rs 896 passed, 2 ignored, rustfmt clean. capability-source-check tests and
`--check` clean. TUI vs the built Rust backend: pass. Desktop typecheck
clean, main vitest 3827 passed / 10 skipped, renderer 1938 passed. The first
main-suite run also failed `managerTombstone` "is bounded…" at 6.1 s under
load; it passed alone and in the full rerun.

Real windows: private Xvfb `:131`, lavapipe, `native-harness serve` on port
18131 with bounded fixture support (spawned sessions, a scripted reply and a
deterministic fixture titler honouring the fixture hub's `autoTitle`), throwaway
HOME/XDG, debug build. [Settings, dark](docs/ui-auto-titles-settings-dark.png),
[Codex catalog menu](docs/ui-auto-titles-codex-model-menu.png),
[pinned Codex saved](docs/ui-auto-titles-codex-pinned.png),
[pending (project name)](docs/ui-auto-titles-pending.png) →
[titled in sidebar and title pill](docs/ui-auto-titles-titled.png),
[typed name kept](docs/ui-auto-titles-label-kept.png),
[History](docs/ui-auto-titles-history.png),
[all eight themes](docs/ui-auto-titles-all-themes.png),
[Gruvbox 720×480](docs/ui-auto-titles-narrow-gruvbox.png),
[Catppuccin Latte 900×500](docs/ui-auto-titles-short-latte.png).

Limits: no real provider was called (no paid titles). Sessions launched by the
desktop host's own `launch.spawn` (Electron-hosted hub) ignore the flag;
Electron titles its agents in the renderer as before. Native's device-saved
name is local, so the hub may still spend one title call for a session renamed
only on this device before its first answer. The restart check reads the hub
journal; the restarted embedded daemon had no rows for the fake sessions (no
provider transcript), so restored history display was proven by the reopen
test, not a restarted window. No Windows/macOS or hardware-GPU capture.

Integration follow-up: title source e0f72be8 was imported as a sanitized squash,
without its credential-bearing ancestry or `apps/desktop/remote-token` artifact.
The Electron host now honors explicit native `autoTitle` requests on all spawn
transports and journals one attempt before inference. A restart after a claimed
but unfinished request marks it skipped, avoiding duplicate paid requests.
Electron/web renderers adopt published host titles and do not request competing
titles. Human names remain authoritative. Host tests use fake completion only.

## Composer top-edge clipping (#26) and title-capsule notices (#27), 2026-10-05

Base d6d943ee. Commits 0d8649d3 (#26) and 3c6d7e2a (#27).

**#26 cause (traced, then reproduced).** The conversation dock was a single
`overflow_y_scroll` column that also held its measuring
`canvas().absolute().top_0().left_0().size_full()`. GPUI's `Div::prepaint`
unions *all* child layout bounds (absolute ones too) into `content_size`, and
`clamp_scroll_position` then adds the padding again, so the dock always had a
phantom `pt + pb` scroll range (28 px; 16 px compact) even when everything fit.
The wheel smoother deliberately leaves `composer_dock_bounds` to the dock, so
wheel/trackpad input over the dock's gutters or card gaps scrolled the
composer (or the approval/question card above it) under the dock's top clip.
The offset is element state keyed by id, so it survived session switches,
hence "sometimes". It's not Windows-specific: the forced app-drawn caption
(`WKS_NATIVE_CAPTION`, as on Windows) and interface sizes don't change it.
A second path showed up in the GPUI matrix: a short window with
attachments and a four-line draft made the composer group alone exceed the
dock's 45 % cap, so reaching Send scrolled its top edge away.

**#26 fix.** The dock is a measured `chat_frame` with two layers. Cards
(pending, approval, questions, child bar) scroll in their own region, capped at
what the measured composer layer leaves of the dock's share (floor 72 px). The
composer layer never scrolls or clips. At rest, geometry, gutters, rounding,
shadows and fade are unchanged (dock rows pixel-identical before/after at
1000×700; only transcript timestamps differ).

**#27.** Conversation notices under the title bar were loose, mostly
warning-colored text over the transcript. `render_title_island` now grows the
capsule into one surface: same surface, border, shadow and 20 px curve, a
hairline seam, then one row per notice. Rows reuse `notice_line`/`notice_tone`
and wrap at the capsule's measured width. Each carries its action (Retry, Open
History) and a keyboard-reachable dismiss. The capsule outline is
pixel-identical and only grows downward. The measured header pushes the
transcript, and new text fades in over 180 ms. Dismissal is per slot and text
and never clears owner state. Retry rows can't be dismissed. Nothing
auto-dismisses or acts. "Change queued" is now info, a plain "Session
created" success. Sidebar UI-bus notices (#4) and OS notifications are
untouched.

Tests (GPUI, deterministic):
- `conversation_dock_wheel_never_clips_the_composer_top`: forced caption,
  1000×700 / 720×480 / 1600×900 / 860×560 × interface 100 % and +3 steps ×
  plain / approval / questions / attachments + 4-line draft (32 cases). Scroll
  state carries over between cases. Line and pixel wheels land on the left and
  right gutters and the top/bottom padding. Asserts the composer's exact bounds
  never change, it stays below the cards' clip, and Send stays inside the
  dock and window. Overflowing approval cards scroll inside their region.
  Before the fix the first case failed:
  the composer moved from 20 px below the dock clip to 8 px above it after one
  3-line wheel. The phantom-only intermediate fix still failed the
  720×480 attachment + draft case (composer top 18 px above the clip).
- `title_notices_grow_the_capsule_into_one_island`: forced caption, three
  sizes. Covers queued / accepted / long refusal: outline unchanged, tray
  attached and inside the island, island clear of the caption buttons, header
  grows by the tray, long text wraps. Also: dismiss collapses back to the
  exact capsule; the same text later shows again; the unavailable-conversation
  error keeps Retry (sends `Refresh`) and offers no dismiss; feature-notice
  dismissal leaves `extras.notice` intact.
- `notices_read_by_what_they_say` extended for the controller receipts.

Full runs (four Cargo jobs, `--test-threads=1`, logs kept): native **361
passed, 1 ignored** (lib 157, UI 153 + 1 ignored, auto_titles_hub 1,
background_process 3, projects_hub 4, protocol 39, rust_hub 4); `cargo clippy
--locked --all-targets --features ui-tests -- -D warnings` and `cargo fmt
--check` clean.

Real windows: private Xvfb `:94` with lavapipe, `native-harness serve` on
127.0.0.1:17998 (`--rich-transcript`, `--pending-questions`), throwaway
HOME/XDG, `WKS_NATIVE_CAPTION=1`. The debug build of d6d943ee sources ran
against the fix. Real `xdotool` wheel input went over the dock gutter.
[Composer and approval, rest | wheel, before then after](docs/ui-dock-clip-composer-before-after.png),
[720×480 dark questions, before then after](docs/ui-dock-clip-questions-compact-before-after.png).
The before build also showed a child view inheriting the clipped offset after
a session switch. #27 used seeded feedback through the real UI: an effort
change answered `queued` by the fixture, a no-op apply ("already uses this
model"), `--session missing-session-7`.
[Before | after, light 1000×700, dark 720×480, pinned missing](docs/ui-title-island-before-after.png),
[all eight themes](docs/ui-title-island-all-themes.png).

Limits: Linux X11/lavapipe only; Windows evidence needs native-client CI
(custom caption and DPI paths were exercised only via the forced-caption
preview and interface zoom, not a real Windows DPI). Attachment/draft growth
was proven in GPUI, not in the real window (no file picker driven). The model
"accepted"/"refused" rows were covered in GPUI only, because the fixture
answers queued. Keyboard activation of the dismiss relies on the shared
`interactive_control` focus/tab-stop path; no dedicated keyboard test. Open
follow-up: below 620 px the composer hint line was meant to hide, but
`.flex()` after `.hidden()` re-displays it. It carries the Working/elapsed
status, so it was left as is.

### Independent integration review of #26/#27

The original phantom-scroll fix and attached notices were merged from exact
`f9db7c15`. Independent tests found two remaining ways to lose the conversation
at a fixed 720×480 window: a long host refusal grew the header to 1504px, and
12 attachments plus a four-line draft and questions grew the dock to 506px.
The original zoom matrix resized with the scaled `px` helper, so its window grew
along with the interface. The new regression holds raw GPUI window pixels fixed,
applies real font scaling, and covers 100%, 125%, 150%, and 200%.

Notices and attachment lists now have bounded scroll regions. At very short
logical heights, ancillary padding and card space compact; text size and the
Working/elapsed line remain intact. The header's budget uses actual rem gutters.
The composer stays stationary; 200% prioritizes non-overlap and visible controls
over a minimum transcript gap. Full notice text remains scrollable to its end.
A dedicated test tabs away/back to Dismiss and activates it with Enter and Space,
retaining the draft and emitting no session command.

Real 200% inspection also caught a paint-only problem with an external input
`max_h`: the text element retained its four-row minimum and painted over Send.
The native composer instead adjusts the input's auto-grow row budget in place,
with a small vendored setter preserving the document, cursor and undo state.
An auto-grow viewport of one row remains multiline; otherwise existing newline
text reached the single-line shaper. The final review report records executed
checks, private window captures, and the required Windows CI follow-up.

Private integration captures (forced Windows caption, Xvfb :98, fixture port
18057, isolated HOME/XDG): [150% after gutter wheel](docs/ui-integration-dock-150.png),
[200% final input/caret/Send](docs/ui-integration-dock-200.png),
[attached notice at 720×480](docs/ui-integration-notice-720.png).
The four-line draft was copied through the private X server's clipboard and
retained exactly. One-row input caret tracking now resolves an offscreen EOF
from its wrapped row and reveals it without impossible symmetric margins.
The narrow action row reserves Send/Interrupt before the ancillary context meter.
No real provider was called; actual Windows DPI/runtime remains a CI gate.

### Shared archive integration review (#28)

Merged exact `8bf632b5` and mobile follow-up `c08e7057`. The archive is hub-owned
visibility state, separate from claudemon's age-derived archived flag. Review
added read/connection fencing and operation identity in the web hook, and a
loading state until the first archive read settles. Native accepts the first
fresh document after reconnect even when its version was reset. Native writes
serialize per session, including migration: restoring during an in-flight legacy
archive now queues the restore after acknowledgement. Disconnect drops uncertain
optimistic state; the next connection re-reads authority and can retry migration.
No archive path stops, deletes, selects another session or clears the draft.

Independent tests reproduced both web-hook races before the fix. The fixed hook
and sidebar tests pass, as do native migration/restore and real-WebSocket reset
regressions. Real isolated-hub Playwright runs passed both `/app` archive tests
and all five `/m` archive tests. Two added mobile cases delay a boot read behind
a newer event and hold all three archive/restore/archive replies; neither stale
response changes the latest visibility. Tests also verify view-token write
refusal, shared restore, retained layout/conversation, and zero lifecycle calls.
Final combined counts and platform limits are recorded in
[the integration report](../../.workspacer/reports/native-feedback-26-28-review.json).

### Independent #29 integration review

Merged exact `9bf2c978` onto `7dc4a054`. Review additionally retained unfinished
provider children ahead of recent terminal siblings at the 32-row limit, made
pending native approvals prevent parent Clear, revalidated Clear against the
current snapshot, and made newer work evidence retire its old clear mark.
Provider clear keys encode the parent/agent pair unambiguously. Explicit older
run/finish timestamps cannot regress the retained provider state. A delayed fleet
read also preserves parsed tool counts: an added real-WebSocket regression
failed with 9 rolling back to 2 before the correction, and passes afterward.
Activity timestamps and late provider tool-count backfill do not resurrect a
cleared completion.

Independent private Xvfb `:99` / fixture `18067` used `--child-lifecycle` and
forced Windows caption. Finished rows remained pixel-identical through focus
changes (decoded RGB region hashes). A visual suspicion of blank rows was
disproved by those hashes; all temporary paint probes and row-clipping/width
experiments were removed. Clear persisted for the one intended provider child,
survived replays, preserved the parent draft, and left its inline record openable.
Opening that cleared record showed its row; returning hid it again. The
fixture's method-only audit recorded reads and zero archive/lifecycle/send calls.
[Focus stability](docs/ui-child-clear-integration-focus.png),
[return with draft retained](docs/ui-child-clear-integration-return.png).

The smoke CLI now accepts repeated `--paint-region X,Y,W,H` checks. With the
lifecycle fixture, use a 1100×800 window, six seconds to settle, focus clicks
`117,469` then `145,149`, and regions `46,200,240,47`, `46,264,240,47`, and
`46,328,240,47`. Each must paint more than a blank background.

Exact combined checks: default native **386 passed, 1 ignored**; no-default
**205 passed**; no-default plus ui-tests **371 passed, 1 ignored**. GPUI was
serialized; Cargo jobs were bounded to four. Strict Clippy, formatting, source
capability guards and Python syntax passed. Windows/macOS execution remains
required in the parent's CI. Provider inventories remain bounded to 32 rows;
at saturation the parent says **Child list capped** and points to its chat.
Stopped Workspacer sessions retain the existing hub visibility/history policy;
Clear does not change that policy or add provider-child History restoration.

## Parent/child chat switching performance (2026-10-05)

Reported: switching to child-agent chats lagged in the dev build. Both a
dev-build overhead and an avoidable production cost were found.

**Dev build.** `make dev-native*` builds the `dev` profile: opt-level 0 with
debug assertions. Read-only `perf` samples of the user's running
`target/debug/wks-native --local` showed its GPUI thread ~90% busy with no
input, in unoptimized taffy layout and debug-only `precondition_check` frames.
The controller republishes the view (up to 30 Hz) on every bus event, and a
no-op republish costs ~23ms of UI-thread work in the dev profile and ~3ms in
release (below). `make run-native-local` uses the release profile.

**Production cost (fixed).** A frame-pointer profile of the switch workload
put 73% of the time in `tree_sitter::Query::new`: `gpui-component` recompiled
each language's highlight queries for every fenced code block it parsed, and
every switch re-parses the visible messages. The vendored highlighter now
shares one compilation per language (see `vendor/gpui-component/WORKSPACER-PATCHES.md`).

**Correctness on switch (fixed).** Row element keys used the selected
(parent) session and per-transcript row numbers, so a child, its siblings
and the parent reused each other's parsed text views and painted the old
text until gpui-component's 200ms deferred reparse. Keys now include the
viewed child (`Workspace::chat_owner`). The parent's turn clock and duration
labels no longer read a viewed child's rows.

**Return latency (improved).** `ViewChild` holds the transcript it leaves
(the parent; up to 8 children/16MB) for the current connection epoch.
Returning shows it at once without a loading state, and still issues its one
selection-fenced read, which folds in place with identity-stable keys. Held
rows never survive a reconnect.

Measured with `make bench-native-switch` (`PROFILE=release` for release),
16-core Linux, idle CPU, p50 of 10 (GPUI) or 20 (controller) cycles:

| GPUI `update_view` + frame (test platform) | dev before | dev after | release before | release after |
| --- | --- | --- | --- | --- |
| parent → child (1000 items) | 313ms | 54ms | 86ms | 7.3ms |
| child → sibling | 313ms | 55ms | 86ms | 7.0ms |
| child → parent (200-item page) | 314ms | 56ms | 86ms | 7.2ms |
| no-op republish | 23ms | 23ms | 3.0ms | 2.8ms |

| Controller, `ViewChild` → target shown | dev before | dev after | release before | release after |
| --- | --- | --- | --- | --- |
| new child | 55ms | 55ms | 17ms | 11ms |
| revisited child (shown / reconciled) | 56ms | 1.2 / 58ms | 17ms | 0.8 / 17ms |
| back to parent (shown / reconciled) | 33ms | 0.4 / 14ms | 18ms | 0.2 / 4.4ms |

Every switch still issues exactly one hub read. "Before" controller numbers
came from the same binary with holding disabled. Release GPUI "before" is the
same tree without the highlighter patch. Limitations: the GPUI bench uses
gpui's test platform (no-op text shaping, no GPU), so it measures element,
Markdown and layout work, not presented frames. The controller fixture
answers immediately, so a real backend's child replay (claudemon re-reads
the child JSONL per call) adds to "new child" and "reconciled" times, but
not to "shown" for held transcripts. Both are reported as measured, not as
perceived latency.

Regression tests: `ui::tests::switching` (first-frame transcript identity,
no parent durations on child rows) and protocol
`returning_to_a_parent_or_child_shows_it_at_once_and_still_reconciles`.
Full native suite passes serialized (`--test-threads=1`). Run in parallel,
`projects_hub` and `rust_hub` tests fail with "a claudemon runtime is already
active in this process". That is the process-wide embedded-runtime guard, which
this change does not touch. It was not re-run on the base commit.

## UI/UX pass: Session, Projects, History, Jobs, Scratch, Model, Setup, Handoff (2026-11-02)

A visual pass on the feature pages that had not had one since they shipped.
Every change was checked in real windows: private Xvfb + Openbox + lavapipe,
debug build, against `native-harness serve --sessions 6 --turns 0
--rich-transcript --catalog`. `--catalog` is new. It is an opt-in fixture with
five folders, two project groups, twelve scratch files, four jobs (failed,
paused, proposed) with run history, and 25+ paged history rows. The default
fixture is unchanged. Captures were taken at 1200×800 in Dark and Light,
720×480 / 760×560, and Nord / Catppuccin Latte.

- **Shared:** secondary buttons had no resting fill and read as text. They
  are now tonal (`chrome::tonal`), and danger buttons get an error wash. A
  hairline separates the sidebar's scrolling list from the usage strip. Launch
  Access (New agent, Handoff) is a segmented control, as on the Model page.
- **Session details:** the session's name is the title, with a status pill
  and a model/context/project line. Name, agent, folder and PR form one fact
  list. Resume is the only primary, and Archive / End session are separate
  titled rows. Context, MCP and Codex cards share one heading style.
- **Model / Setup:** Refresh moved onto the Model row, and Effort and Context
  share a row. Access is a real segmented control with the current mode.
  Setup's Recheck is in the header, and install state is a pill.
- **History:** flat rows that open on click, with Resume/Hide/Delete as quiet
  hover actions; previously every row had a blue Open button. Ended rows drop
  the status badge, and empty and no-match states explain themselves.
- **Projects / Scratch:** the "Pin folder" card no longer leads the page;
  pinning is now Add folder in the FOLDERS heading. Project and folder cards
  share one style with busy-dot counts, and the editor previews the mark.
  Scratch has a project switcher instead of naming the project twice, plus
  real empty and error states.
- **Jobs / Handoff / PR:** proposals sit in a warning-toned "Needs your
  approval" group with one primary Approve. Schedules are written in plain
  words with the next run, and load errors offer Try again. Handoff's mode is
  a segmented control and its brief is radio rows. A failed PR branch lookup
  is now a quiet info line.

Before / after (dark, 1200×800):
[session](docs/ui-pass-session.png), [model](docs/ui-pass-model.png),
[setup](docs/ui-pass-setup.png), [history](docs/ui-pass-history.png),
[projects](docs/ui-pass-projects.png), scratch (capture removed with the feature),
[jobs](docs/ui-pass-jobs.png). After only:
[light](docs/ui-pass-light.png), [narrow](docs/ui-pass-narrow.png).

Limits: the fixture serves no `pr.*`, `mcpServers` or live permission mode.
Because of that, the linked-PR header and review threads, the MCP card, and a
selected live Access mode are covered by GPUI tests rather than captures.
There were no Windows/macOS or hardware-GPU checks.

Checks on the final branch: the full native suite (`cargo test --locked
--features ui-tests --no-fail-fast -- --test-threads=1`) ran **675 passed,
1 ignored, 0 failed** (the bin target alone: 337 passed, 1 ignored).
`cargo clippy --locked --all-targets --features ui-tests -- -D warnings` was
clean, and rustfmt was clean on every touched file. New GPUI tests cover:
History row click versus Hide, the Hidden empty state's "Show all", a failed
Jobs load with Try again, linking a pasted PR URL on Enter, a failed Scratch
read with Try again, and the pin-folder form staying hidden until `i`.

## Visual pass: model names, composer menus, MCP prompts, harness binaries (2026-11-29)

Real windows: private Xvfb `:147`, Openbox, lavapipe, debug build, against
`native-harness serve --sessions 6 --turns 0 --rich-transcript` (and
`--sessions 3 --catalog` for the README captures); Settings → Agents was also
captured against an embedded `--rust-local-dir` backend so Version/Update run
on this machine. The fixture now carries MCP prompts in the first session's
`slashCommands`, a third session reporting "Opus 5.5 (1M context)", and
round-trips `agents.binaries` through `launch.providers`.

Fine as built: the New Agent composer row at 1400 and 1000 (it wraps onto two
rows at 800), each menu, the model search ("son" leaves Sonnet), Codex's access
menu offering only Ask/Full access, "Opus 5.5 · 1M" in the sidebar and title
badge, MCP rows reading "demo MCP · Greet someone by name" / "github MCP
prompt", and the Binary path group with a refused path ("Nothing exists at
that path."). Fixed: the Select's focus border was square around the round
pill after a pick, and the version line read "installed via unrecognised
install". README New Agent captures were refreshed (the old ones showed the
pre-dropdown composer).

Open: a menu opened from the bottom composer is snapped up over its own
trigger (the vendored Select anchors below and snaps to the window; opening
above needs a small `gpui-component` patch). The 180 px model pill truncates
"Provider default · GPT-6 Astra"; widening it wraps the row at 1000.

Checks: `cargo test --features ui-tests -- --test-threads=1` **784 passed,
1 ignored, 0 failed**; strict Clippy (`--features ui-tests --all-targets`)
clean; claudemon `cargo test` 1215 passed, 2 failed (the known
`task_output_reads_only_the_named_tasks_own_log` and
`scans_parent_and_child_transcripts_for_subagents_and_background_tasks`),
4 ignored. Linux only.

## Alias versions from startup (2026-11-29)

A bare alias (`opus`, `sonnet[1m]`) now reads with its version ("Opus 5.5")
from the first frame instead of only after a live session reports. Live
reports are saved to `native-model-versions.json` beside
`native-settings.json` and loaded at startup (not in `--demo`); at every
connect the controller reads `launch.models` once and takes the hub's
transcript-derived labels as an in-memory guess (never saved). Newest wins
across both, so neither a stale report nor an older guess downgrades a name.
With nothing known the family alone is shown. A generation counter renames
the cached Claude catalogs, so the New Agent and title-model menus rebuild.

Real window: private Xvfb, Openbox, lavapipe, debug build, against
`native-harness serve --sessions 3 --turns 0` (its catalog now carries
hub-style labels; no session reports a model). Right after launch the sidebar
reads "Sonnet 5.5" and the model menu lists Sonnet 5.5, Opus 5.5 and Haiku.
Checks: `cargo test --features ui-tests -- --test-threads=1` (342 library,
370 GPUI with 1 ignored, 59 protocol, all other suites passed) and strict
Clippy (`--all-targets --features ui-tests`) clean. Linux only.

## Composer menus open upward, no default model named, Binary path width (2026-11-29)

Follows the open items of the visual pass above. The New Agent harness,
model and access menus open above their pill with a 6px gap and line up with
its left edge, through a new opt-in `Select::menu_above` in the vendored
gpui-component (see its `WORKSPACER-PATCHES.md`); the model menu's search
field stays at the menu's top. The model pill and first row read just
"Provider default" for every harness, and no catalog row is marked as the
default; the Settings title-model menu matches ("Default" for Claude, whose
title default is Haiku). The 180 px pill now fits its usual labels and was
kept. The Binary path field fills its row, with Save and Auto-detect beside
it.

GPUI tests: `composer_menus_open_above_their_pill`,
`model_menus_do_not_show_which_model_is_the_default`,
`binary_path_field_fills_its_row_and_wraps_when_narrow` (the test platform
did not reproduce the 220 px field; the real window did, before the fix).
Real windows: private Xvfb, Openbox, lavapipe, debug build, against
`native-harness serve --sessions 3 --turns 0 --catalog`: each menu open at
1400 × 850 (dark), Codex chosen with its closed pill and its model menu, and
Settings → Agents → Claude's Binary path at 1400 and 1000 wide. The README
model-menu capture was refreshed. Not changed: the effort menu's "Default ·
High" and Diagnose's "Sonnet 5.5 (default)" note, which are separate helpers.

Checks: `cargo test --features ui-tests -- --test-threads=1` (343 library,
373 GPUI with 1 ignored, 59 protocol, all other suites passed) and strict
Clippy (`--all-targets --features ui-tests`) clean. Linux only.

## Long chats (2026-12-22)

Measured with `make bench-native-long-chat PROFILE=release`: 250 turns
(809 rows, 4.2 MB), 1400 x 1000, real text shaping, no GPU. 4-core Linux,
release without LTO, median of three alternating runs, p50 / p95 / max in ms:

| | before | after |
| --- | --- | --- |
| switched chat (240 earlier rows), idle frame | 228 / 297 / 314 | 3.0 / 3.6 / 3.8 |
| switched chat, opening | 750 / 800 / 891 | 7.3 / 7.9 / 434 |
| a reply streaming in to 60 KB, frame | 20.3 / 73 / 89 | 4.5 / 22 / 32 |
| six steps open, idle frame | 23.0 / 24 / 24 | 8.1 / 9.2 / 11 |
| opening the chat | 24.6 / 28 / 74 | 9.7 / 13 / 58 |
| idle frame | 5.7 / 5.9 / 7.2 | 3.0 / 3.3 / 4.4 |
| scrolling up | 4.9 / 8.2 / 18 | 3.7 / 8.6 / 22 |
| scrolling back down | 4.9 / 9.0 / 19 | 3.1 / 4.6 / 13 |
| opening one step | 26 / 56 / 59 | 28 / 38 / 39 |

`native-harness bench-long-chat --items 3000`: publishing while older pages are
held, worst 1.0 ms before, 0.05 ms after. Loading an older page still refolds
the whole window (0.8 ms for the first page, 5 ms for the twelfth), on the
controller thread. Peak memory after scrolling the chat is flat: 84 MB at 25
turns and 97 MB at 600 before, 81 and 92 MB after.

The first drawing of a switched chat still measures every earlier message once.
First-time scrolling up still parses each message on the UI thread.

Real windows (private Xvfb, lavapipe, `native-harness serve --turns 400
--rich-transcript`), old and new builds: scrolled up they are pixel-identical;
at the newest message some lines sit one pixel away, because a block laid out
on its own rounds to whole pixels by itself. Tests: every native suite passes
in release with debug assertions on for the GPUI suite, except
`wheel_notches_glide_instead_of_jumping` and
`file_viewer_contains_keys_over_a_nonempty_draft`, which fail the same way in a
release build without this change. Clippy clean. Linux only.

## Long chats, the heavy parts (2026-12-25)

`make bench-native-long-chat` now also runs `bench_long_chat_heavy_parts`
(`src/ui/tests/heavy_chat.rs`). 200 turns, 1400 x 1000, real text shaping, no
GPU, 4-core Linux, release without LTO, one run of each build back to back,
p50 / p95 / max in ms:

| | before | after |
| --- | --- | --- |
| a turn's 20 file diffs open (4,000 lines), idle frame | 431 / 761 / 895 | 7.5 / 8.5 / 15 |
| History page, idle frame | 75 / 148 / 150 | 2.3 / 2.4 / 4.4 |
| History page of edits, idle frame | 92 / 184 / 189 | 2.2 / 2.3 / 2.3 |
| a reply streaming in after 600 edits | 8.2 / 13 / 16 | 4.9 / 9.4 / 11 |
| switched chat, resize step | 19 / 20 / 23 | 7.2 / 7.6 / 10 |
| opening the chat | 12 / 12 / 29 | 8.3 / 8.5 / 26 |
| opening one step | 31 / 41 / 46 | 19 / 34 / 35 |
| 57 KB code block, slowest frame | 369 | 214 |

A key typed into the composer costs one frame: 3.5 ms, 3.6 ms with a 60 KB
draft, 5.7 ms when that draft is a single line. The resize, opening and code
rows come from the Linux text system alone (`vendor/gpui/WORKSPACER-PATCHES.md`,
shaped words); macOS and Windows shape text with the system's own.

Not changed: the first frame of a very long code block, and opening a step with
a long output, still lay out and color their text on the UI thread.
