# Workspacer's GPUI patch

This is the crates.io `gpui` 0.2.2 source (`src`, `resources`, `build.rs`,
manifest, README and Apache 2.0 license; examples, tests and docs omitted, and
their targets removed from `Cargo.toml`). `apps/native/Cargo.toml` pins it
through a crates.io patch. 0.2.2 is the newest release; reapply on upgrade, or
drop this copy once upstream fixes text truncation.

`src/elements/text.rs`, `TextLayout::layout`: truncated text (`truncate()` /
`text_ellipsis()`) measured incorrectly across taffy's measurement passes.

- The measurement cache key now includes the truncation width. Upstream
  returned any cached size for unwrapped text, so text first measured
  unconstrained kept that size when flex later shrank its box: clipped, never
  "…". With wrapping on, a tiny first measurement stuck at a lone "…".
- Each measurement starts from a clone of the original text runs. Upstream
  `truncate_line` rewrote the captured runs in place, so after one truncating
  pass a later pass applied the first run (e.g. bold) to only a few characters.

`truncated_text_ellipsizes_at_its_flex_width_and_recovers` (apps/native UI
tests) pins the first fix and fails against upstream 0.2.2. The test platform's
text system ignores fonts, so the second is checked by real-window captures
(`apps/native/VALIDATION.md`, 2026-10-03).

`src/window.rs` + `src/elements/div.rs`: keyboard-only focus styles, as CSS
`:focus-visible` (2026-10-06). GPUI focuses a focusable div on mouse-down, so
a `.focus(..)` ring outlived every click: a native chip or disclosure toggled
off by mouse kept its accent border, reading as still "on", until focus moved.

- `Window` records whether the latest key or pointer press was a key
  (`dispatch_event`: `KeyDown` sets it, `MouseDown` clears it) and exposes it
  as `Window::last_input_was_keyboard()`. When it changes, after the event is
  handled, only the view that drew the focused element is marked dirty
  (`DispatchTree::view_id_for_node`). Not a window refresh (re-renders every
  cached view), not `cx.notify` (runs the entity's observers), and not before
  dispatch (`dispatch_key_event` draws a dirty window first): each added a
  frame that broke the native transcript's page-up/follow tests. It starts
  as pointer, so focus set programmatically at startup draws no ring.
- `InteractiveElement::focus_visible(..)` is `.focus(..)` gated on that flag.
  Upstream 0.2.2 has neither; check a newer release for an equivalent before
  reapplying on upgrade.
- Test support only: `Window::rendered_borders()` lists the last frame's
  visibly bordered quads in logical pixels, so UI tests check the painted ring.

Pinned by `pointer_focus_draws_no_ring_but_keyboard_focus_does` and
`fleet_wakes_render_as_named_worker_cards_not_user_bubbles` (apps/native UI
tests); both fail with `.focus(..)` in `chrome::interactive_control`.

Test support only, for text-selection UI tests (2026-10-06):

- `Window::rendered_fills()` (`src/window.rs`) lists the last frame's
  solid-filled quads in logical pixels, so a test can find a painted
  selection highlight by the theme's selection color.
- `VisualTestContext::simulate_events_in_one_frame(..)`
  (`src/app/test_context.rs`) dispatches several events with no frame drawn
  between them. The other `simulate_*` helpers draw after every event, so
  they cannot reproduce a touchpad tap or synthetic click whose press and
  release arrive before the next frame. (`Window::dispatch_event` cannot be
  called from outside the crate: it returns a crate-private type.)

Used by `island_controls_do_not_select_the_transcript_under_them` (apps/native).

`src/text_system/line_wrapper.rs`, `LineWrapper::is_word_char`: the
typographic apostrophe U+2019 (’) is a word character, like the ASCII `'`
upstream already lists (2026-11-05). Upstream broke a line between `you` and
`’re`, leaving a lone `’re` at the start of the next line. This changes
wrapping only in lines with a ’ at a wrap point. Pinned by `test_is_word_char`
(this crate) and `a_contraction_never_wraps_at_its_apostrophe` (apps/native UI
tests; fails against upstream 0.2.2).

`src/text_system/line_wrapper.rs`, `LineWrapper::wrap_line`: a word that fits
on a line is never broken by character (2026-11-05). Upstream returned a
boundary before it updated `prev_c`, so after every wrap `prev_c` still held
the character before the one that overflowed:

- When a space overflowed, upstream wrapped at the space itself, and the word
  after it (with `prev_c` still its predecessor's last letter) was never a
  break candidate. If space plus word did not fit the new line, the word was
  force-broken by character, apostrophe or not. A run of spaces could also
  become a line of its own.
- When the first letter after a space overflowed, `prev_c` stayed a space,
  so the second letter became a candidate: a long word left a one-letter line.

The patch updates `prev_c` before the overflow check, and a space after the
line's first word no longer triggers a wrap: it hangs past the edge, as in
CSS, and the next word starts the next line. Leading indentation and lines of
only spaces wrap as before. This changes wrapping only where a space or the
letter right after one overflowed. Pinned by
`test_wrap_line_after_overflowing_space` (this crate; the existing
`test_wrap_line` cases are unchanged) and
`a_word_that_fits_a_line_never_breaks_mid_word` (apps/native UI tests; fails
against upstream 0.2.2).

`src/elements/list.rs`, `ListState::scroll_by`: a scroll top with a negative
`offset_in_item` no longer panics (2026-12-14). `scroll_to` stores such an
offset as given. Upstream then took any forward scroll that stayed short of
the current row's start as a `seek_forward` to a height behind the cursor,
which asserts "cannot seek backward". On Windows the panic happens inside the
window procedure, cannot unwind, and aborts the app. The patch uses
`seek_forward` only when the target is at or past the cursor and otherwise
seeks from the start. Pinned by
`a_negative_row_offset_then_scrolling_down_does_not_abort` (apps/native UI
tests; fails against upstream 0.2.2).

Linux launch and idle cost (2026-12-22):

- `src/platform/linux/text_system.rs`: installed fonts are scanned on their own
  thread while the platform connects to the display and the GPU; the first use
  of the text system waits for the rest. Upstream scanned them first (about
  2,000 faces: 26 ms, or 300 ms with a cold disk cache). Scanning on several
  threads was slower with a warm cache (they contend on `mmap`).
- `src/platform/blade/blade_renderer.rs`: the render pipelines are built by the
  first frame drawn, and again only when the surface's format or alpha mode
  changes. Upstream built them with the window and on every transparency
  change; a Wayland window opens transparent and turns opaque before it first
  draws, so it compiled all of them twice.
- `src/platform/linux/wayland/{window,client}.rs`, with
  `PlatformWindow::on_wants_frame` (`src/platform.rs`, `src/window.rs`): the
  frame loop stops when a frame would do nothing, and `resume_frames` restarts
  it after the event loop pass that made one needed. Upstream asked for a frame
  callback on every display refresh, waking an idle app and the compositor.
  Pending surface state (an acked configure, an opaque region) counts as
  needing a frame, since it is applied by the commit. X11 keeps its timer.

These need a real compositor, so no unit test pins them: see
`apps/native/VALIDATION.md`, 2026-12-22, for how they were measured.

Test support only (2026-12-22): `NoopTextSystem::layout_line`
(`src/platform.rs`) asserts that the font runs do not cover more than the
line's text. DirectWrite slices by those lengths and aborts the app when they
pass the end, while the other platforms ignore the excess, so UI tests on any
platform now catch it.

`src/platform/linux/x11/client.rs`, `X11Client::run`: X11 events already read
into xcb's queue are handled before the event loop sleeps (2026-12-22). A
request that waits for its reply (`map_window`, RandR, properties) also reads
the events that arrived before it, and the loop only wakes when the socket is
readable. When the first window's `MapNotify` and `Expose` were taken in that
way, nothing was drawn: the window stayed black until the pointer moved over
it. No test covers this (it needs an X server); launch on Xvfb several times
and capture the window without sending input.

`Window::list_item_width()` (`src/window.rs`, set by `List::prepaint` in
`src/elements/list.rs`, 2026-12-22): the exact width the enclosing list is
laying its items out at, or `None` outside one. gpui-component's `LazyBlock`
uses it to tell, before layout, whether a remembered height still holds.

Benchmarks only (2026-12-22): with `WKS_BENCH_REAL_TEXT` set, the test
platform shapes text with `CosmicTextSystem` (Linux) instead of
`NoopTextSystem`, so `make bench-native-long-chat` measures real shaping and
wrapping. Tests do not set it.

`TextLayout::visit_lines` and `TextLayoutLine` (`src/elements/text.rs`,
2026-12-23): walks a text's lines once, giving each line's start, origin,
height and shaped layout. `position_for_index` starts from the first line on
every call, so a caller that needs a position per character was quadratic.
gpui-component's selection scan uses it.

Decoded images are released (`DecodedImages` in `src/elements/img.rs`,
`App::release_unused_images` in `src/app.rs`, 2026-12-23). Upstream keeps every
`ImageSource::Image` it ever drew, decoded and in the texture atlas, until the
app exits. Now the ones shown least recently go once they take more than 16 MB:

- What any frame shows is never released. `img` puts an `ImageInUse` in the
  window's element state for each image it draws. GPUI carries that state from
  frame to frame, also for a cached view it draws again without rendering, and
  drops it with the last frame that used it. This holds per window, so an image
  open in two windows stays until both are done with it.
- It runs at the end of `flush_effects`, and waits for a later one while any
  window has a frame drawn but not presented, or is being updated. Before that
  frame is presented the GPU can still read the one before, and removing a tile
  whose upload is pending would panic in the Blade atlas. The test platform
  never presents, so tests skip only this wait.
- An image that comes back is decoded again off the UI thread. Its size is
  remembered, so it keeps its room meanwhile and nothing moves.
- `ImageSource::Resource` (paths, URLs), `Render` and `Custom` are as upstream.

Native tests: `apps/native/src/ui/tests/images.rs`, through the test-only
`App::decoded_images()` and `Window::image_tiles()`.

A list item can correct its height in the frame that finds it wrong
(`src/elements/list.rs`, `src/window.rs`, 2026-12-23):

- While `List` prepaints its items, `Window::list_held_line()` is the line the
  reader is on: the top of the last frame while that is still in view, else the
  top of the list. An item calls `Window::relayout_list_item(shift)` when its
  content has other heights than it was laid out with. The list then drops the
  pass, scrolls by `shift` (how far the held line moved within the item), and
  lays out again before anything is painted. Upstream only did this once, for
  autoscroll.
- A list pinned to its end stays pinned, and `scroll_to` keeps its target.
- At most 12 passes a frame; if the last still found something, what it drew
  stands and the view is notified for another frame. Items that never call it
  take one pass, as before.

gpui-component's `LazyBlock` uses it. Native tests:
`apps/native/src/ui/tests/switched_chat.rs`. Test support only:
`Window::clear_debug_bounds()`, since a frame never forgets the bounds of an
element that is gone.

`src/elements/list.rs`, `ListState::item_at(y)` (2026-12-23): the item the
last layout put at a window height. The chat's turn rail marks the turns in
view with it, painting after the list in the same frame. Upstream has only
`bounds_for_item`, which knows no item while a bottom-aligned list sits at its
end (`logical_scroll_top` is then the item count), so the list now keeps the
scroll top its layout resolved (`last_scroll_top`). `shows_everything()` says
whether that layout left nothing to scroll to, counting the padding and rows
not measured yet. Pinned by `the_turn_rail_marks_what_is_in_view` and
`a_tall_dock_over_a_fresh_chat_keeps_the_marks` (apps/native UI tests).

`src/platform/linux/text_system.rs`, `load_family` (2026-12-24): Noto Color
Emoji may be asked for by name. Upstream skips any family without the letter
"m" and removes it from the font database, so naming the emoji font took colour
emoji from the whole app. Reactions name it, because fallback finds ❤️ and 😄
in a text font first (`apps/native/src/ui/conversation/reactions.rs`).

`src/platform/linux/text_system.rs` and `Cargo.toml`, shaped words
(2026-12-25): `cosmic-text` is built with its `shape-run-cache`, which keeps
the shape of every word it has shaped. Without it each word made a new shape
plan for its font, two thirds of the cost of new text on Linux (the first
frame of a long message, a resize, each publish of a reply). The shapes hold at
any text size. They are trimmed every 128 KiB of shaped text and dropped when
the fonts change. The cache does not know a word's direction, so a line that
may run right to left goes without it.

`App::retire_image` (`src/app.rs`, with `Window::shows_image` and
`Window::holds_image` in `src/window.rs` and `Scene::shows_tile` in
`src/scene.rs`, 2026-12-25): drop an image once no window's last frame has it
and that frame has been presented. The browser pane replaces its picture up to
60 times a second. Upstream's `drop_image` at once would take a texture the GPU
may still be reading, and a cached view that is replayed may still name the
tile. The wait is the one `release_unused_images` already had. A picture no
window ever drew is let go without waiting, so a hidden window that receives
frames does not collect them.

The app draws 1280 × 800 and 1920 × 1200 pictures this way with one tile held
and flat memory (`apps/native/examples/browser_frames.rs`; the tile count is
pinned by `replaced_frames_leave_one_tile` in the native UI tests).

`From<Vec<PathBuf>>` for `ExternalPaths` (`src/interactive.rs`, 2026-12-29):
upstream's field is private to the crate, so a UI test could not drop files on
a window (`apps/native/src/ui/tests/attachments.rs`).

`src/elements/div.rs`, `register_tooltip_mouse_handlers` (2027-01-01): a tooltip
still waiting to show is dropped when its element is painted and is no longer
what the pointer is on. Upstream cancels it only on a mouse move, so a
right-click within half a second of reaching a row, with the pointer then held
still, showed the row's tooltip over the menu the click had opened. Pinned by
`a_menu_keeps_the_tooltip_of_what_it_covers_away` (apps/native UI tests; fails
against upstream 0.2.2).
