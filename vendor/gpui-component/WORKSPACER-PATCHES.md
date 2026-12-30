# Workspacer's GPUI Component patch

This is the crates.io `gpui-component` 0.5.1 source, with its Apache 2.0 license
and locales. The native Cargo manifest pins this copy through a crates.io patch.

Two small TextViewStyle additions keep the native transcript in the component's
existing Markdown renderer, preserving selection across paragraphs, lists,
tables and code, and its asynchronous parse cache:

- `on_link_click`: an optional application callback instead of the default
  system URL opener. Only real link clicks invoke it; selection retains the
  upstream behavior. Callback identity is intentionally excluded from style
  comparisons to avoid reparsing on every render. Native view IDs include the
  session, and the callback checks current session ownership and cwd on click.
  When `on_link_click` is set, Markdown/HTML images are not loaded by the
  component at all: `node.rs` renders an inline image label (alt text or file
  name) whose click goes to the same callback with the image's link, or its
  source when unlinked. Upstream `img(url)` would read a path from the client's
  own disk (wrong machine for a remote agent) or fetch any URL unasked, and its
  click handler called `cx.open_url` directly with any scheme.
- `linkify`: optional application link detection for Markdown. Each text
  run and inline code span outside a link, and each code block's text, is
  passed to the callback with its `LinkifySource` during the (background)
  parse. Returned `(byte range, url)` pairs become links routed through
  `on_link_click` like a written link: their own inline nodes in paragraphs
  (`push_linkified` in `format/markdown.rs`; `NodeContext::in_link` keeps
  link text untouched), and `CodeBlock::links` drawn over the syntax colors
  in code blocks. Only presence takes part in style equality. Native chat and
  tool output pass `wks_native::path_detect::links`; the file viewer's
  document preview does not.
- `on_link_hover` / `on_link_menu`: optional application callbacks from
  `Inline`. Hover reports `Some(url)` on entering a link and `None` on
  leaving it, tagged with the reporting run so a late `None` cannot clear
  another run's link. A right-press on a link calls the menu callback with
  the window position and stops propagation (no selection starts). A link's
  release now opens it only for the left button, so a right-click never also
  opens it.
- `unordered_list_marker`: an optional visual bullet override. The default
  preserves upstream behavior; the native transcript chooses a round bullet.

- `prose`: optional `ProseColors` for desktop-chat parity. When set, bold and
  italic use a bright color, inline code uses an accent color/background and
  the theme mono font (per-run family in `inline.rs`), bullets/ordered markers,
  headings (h1/h2 underlined) and rules use app colors, and fenced code gets a
  bordered panel with a language header. Tables render through
  `render_prose_table` (rounded frame, tinted bold header, hairline rules,
  zebra stripes, smaller cells sized by content share but never narrower than
  their longest word, shaped in the cell's font (bold header, mono code with
  its thin-space margins) and capped at 12em (about twenty code characters) so
  URLs and long paths still wrap; cells are blocks
  with text alignment and clipping, not flex rows, so text wraps inside its
  column) and blockquotes get a slim marker-colored rail with muted italic
  text. `None` keeps upstream rendering.

  A table whose word minimums fit fills the width with no scroll affordance.
  When they cannot fit (many columns, a narrow chat or preview, a large
  interface size) `ProseTableFrame` keeps them and scrolls the rows sideways
  inside the fixed frame (desktop parity: `overflow-x: auto`): trackpad or
  Shift+wheel, an always-visible draggable scrollbar strip under the rows,
  and Left/Right once the frame is focused (click or Tab; it is a tab stop
  only while it scrolls). A plain vertical wheel keeps scrolling the page
  (`restrict_scroll_to_axis`). Each table keeps its scroll handle in keyed
  element state (first cell's source offset). Whether it overflows comes from
  the previous layout; a mismatch triggers one deferred redraw.

  In prose mode inline code is drawn by `Inline` as rounded (4px), padded quads
  per visual line instead of square text-run backgrounds, and the Markdown
  parser surrounds each code span with thin spaces (U+2009) for margin; those
  are stripped from copied selections (`format/markdown.rs`, `text_view.rs`).
  `inline_code_family` (optional, prose mode) replaces the theme mono font for
  inline code spans and for their table-width measurement. GPUI shapes a line
  at one size, so Workspacer passes a JetBrains Mono twin whose glyphs are
  drawn at 90% to match the desktop's 0.9em inline code. `None` keeps the
  theme mono font. It takes part in style equality, so changing it reparses.

  GPUI's `TextLayout::position_for_index` ignores text alignment while line
  painting applies it, so in right/center-aligned text (table cells) the
  quads are shifted by the same per-line alignment offset.

- `TextView::handle()` returns a `TextViewHandle` over the view's state:
  top-level heading text with block indices (`Node::heading` in `node.rs`),
  top-level block kinds (`Node::kind_name`, used by native UI tests), and
  scrolling of the `scrollable` virtual list. The native file viewer uses
  it for keyboard scrolling and same-document `#heading` links in rendered
  Markdown files. It reads parsed state only; parsing is unchanged.

Two upstream bug fixes in the same files:

- A non-list root passed `is_last = true` to every block, so chat Markdown had
  no paragraph gaps; only the final block is now last (`node.rs`).
- Style updates now re-highlight with the new style's `highlight_theme`
  instead of the theme captured at creation (`text_view.rs`), so switching
  appearance recolors code already on screen.

One performance patch outside the text renderer:

- `highlighter/highlighter.rs` shares each language's compiled tree-sitter
  queries (combined injections/locals/highlights plus its injection
  languages' highlights) across every `SyntaxHighlighter`, keyed by the
  requested language name; `LanguageRegistry::register` clears the cache.
  Upstream recompiled them for every fenced code block on every first parse,
  which was most of the native chat's cost of switching conversations (about
  86ms of UI-thread work per switch in a release build, measured with
  `make bench-native-switch`).

Text changes are confined to `src/text/{style,inline,node,text_view}.rs` and `src/text/format/markdown.rs`. Reapply them explicitly
when upgrading GPUI Component. Do not modify the user's Cargo registry cache.

Native interaction polish also patches:

- `src/button/button.rs`: hovered buttons use their variant/theme foreground,
  replacing an accidental hardcoded red foreground.
- `src/styled.rs`: focus rings use 80 percent of the theme ring color so keyboard
  focus remains visible. The native client supplies its palette accent as ring.
  `focus_ring` also draws only while `Window::last_input_was_keyboard()` (the
  vendored GPUI focus-visible patch), so a clicked Button, Checkbox or Radio
  does not keep a ring after the press; Tab still shows it.
- `src/input/search.rs`: `InputState::open_search` (the `Search` action's
  handler, made callable) and `InputState::search_query` (the open panel's
  query). The native file viewer's Ctrl+F switches a rendered Markdown
  document to its source and opens search in one key press; dispatching the
  `Search` action could not, because the source input is not in the
  rendered dispatch tree until the next frame. Search behavior is unchanged.
- `src/input/lsp/mod.rs`: `InputState::is_context_menu_open` is public. A
  floating editor closes on a press beside it, and the field's own menu
  hangs over its edge.

- Selection under the glyphs (`text/inline.rs`): upstream `Inline::paint`
  painted the text and then the selection quads on top, so any opaque
  `theme.selection` (native once used its row-highlight color) hid the
  selected text entirely — selected code blocks became blank rectangles.
  Selection is now painted after inline-code backgrounds and before the text,
  matching the order `input/element.rs` already uses. Native also keeps the
  selection color translucent, per palette.

- Selection in reading order (`text/inline.rs`, `text/text_view.rs`):
  upstream `Inline::layout_selections` selected every character inside the
  rectangle spanned by the drag's start and the pointer
  (`selection_bounds`/`point_in_text_selection`). A rectangle has no
  direction, so a drag up and to the right (or down and to the left) took
  in the upper line from the leftmost of the two x positions, text the
  pointer never reached, and copied it. `TextViewState::selection_points`
  now hands each `Inline` both points, and `selection_carets` turns each
  into a caret (after every character before the point in reading order:
  lines above, then the point's own line up to the character middle). The
  selection is the span between the carets. This works across paragraphs,
  list items and table cells of one TextView: a point above an `Inline`
  is caret 0 and a point below is its end.
  `visual_box` also corrects GPUI's soft-wrap affinity: `TextLayout::
  position_for_index` reports a wrap index at the end of the line it ends,
  so the first character of every wrapped line was hit-tested on the line
  above and dragging back to a wrapped line's start missed it. A selection
  that starts at a wrap paints from the next line's start for the same
  reason. Regression tests: `text::inline::tests` here and the native
  `chat_selection_follows_the_drag_in_reading_order`.

- Hit-tested selection presses (`text/text_view.rs`): upstream started a
  selection on any left press inside the view's `bounds`, even one aimed at
  an occluding element painted over the text. The native chat scrolls under
  its floating title island, so a press on a notice's dismiss (or any island
  control) also started a transcript selection. The view now inserts a
  `Normal` hitbox in prepaint. A press starts a selection only where
  `hitbox.is_hovered` (so `.occlude()` above it wins). Any other press
  clears the selection, in the capture phase so a control that stops
  propagation still clears it. This merges upstream's "press outside the
  bounds clears" listener. Separately, the mouse-up listener was only
  registered when a frame had been painted mid-drag. A press and release in
  one frame (a touchpad tap, a synthetic click) left `is_selecting` set, and
  the selection followed the hovering pointer until the next release. The
  release is now always observed (capture phase), and a mid-drag move with
  no button pressed ends the drag. Regression test: native
  `island_controls_do_not_select_the_transcript_under_them`.

- Highlight queries for C#, Swift, CMake, GraphQL and Proto (`highlighter/languages.rs`):
  upstream registers these grammars with an empty highlights query, so files
  in those languages parsed but drew uncolored in the editor, code blocks and
  review diffs. Each now uses its grammar crate's own `HIGHLIGHTS_QUERY`; its
  dotted capture names fall back to the theme's base names. Their crates do
  not export one for GraphQL and Proto, so those queries live beside the other
  vendored ones: `languages/proto/highlights.scm` is tree-sitter-proto's own
  (MIT), and `languages/graphql/highlights.scm` is written here, since
  tree-sitter-graphql ships none. Regression test: native
  `ui::syntax::tests::grammars_without_upstream_queries_still_highlight`.

- Unchanged Markdown sends nothing (`text/text_view.rs`): `TextView::markdown`
  sent the whole text to its parse task on every render, where it was
  compared against the last parse. `TextViewState` now remembers the text it
  last sent and skips the send when it is the same, so a transcript frame
  costs a comparison per visible message instead of a channel send.

Reapply these interaction changes explicitly when upgrading the component.

Chat quoting adds one hook:

- `TextView::on_selection` (`SelectionFn` in `style.rs`, wired in
  `text_view.rs`) reports a selectable view's selection to the application:
  the selected text and the release position when a drag ends with text
  selected, and `None` when a press clears it. The native chat offers its
  Quote action from it. A selection dropped by a reparse is not reported.

Inputs no longer mark themselves dirty on every paint:

- `input/element.rs`, `TextElement::paint`: upstream ended each paint with
  `cx.notify()` (and a second one inside `update_scroll_offset`). A notify
  during paint schedules no frame; it marks the input, and every view it is
  drawn inside, dirty for whichever frame comes next. A cached view containing
  an input was therefore never reused, so nothing above an input could be
  kept across frames. The paint now notifies only when it settled something
  the next frame must show (bounds, cursor, selection, scroll size or scroll
  offset changed). `input/state.rs` gains `clamp_scroll_offset`, the same
  clamp as `update_scroll_offset` without the notify, returning whether the
  offset moved. Native relies on this for the docked terminal: the rest of
  the window is a cached view while a shell prints (`MainView` in
  `apps/native/src/ui.rs`).

Pictures the application has loaded are drawn inline:

- `TextViewStyle::images` (`text/style.rs`): a map from an image's source,
  exactly as the document writes it, to a decoded `gpui::Image`. With
  `on_link_click` set the component still loads nothing itself (see above);
  an image whose source is in the map is drawn in place of its label
  (`node.rs`, scaled down to the column, never up) and keeps sending its click
  to the application. A different map (by pointer) makes the style unequal,
  so the document is drawn again when the pictures arrive. The native file
  viewer fills it from the session's machine (`wks_native::document::images`,
  `Request::DocumentImages`); web addresses are never fetched.
- `TextViewHandle::block_count` (`text/text_view.rs`): how many blocks the
  scrollable list holds. The list is sized by the first render after a parse,
  so a scroll requested between the two would be dropped; the viewer waits
  for it before scrolling to a heading another document linked to.

Select menus can open upward:

- `src/select.rs`: `Select::menu_above(bool)` (`SelectOptions::menu_above`,
  default `false`, so upstream behavior is unchanged). When set, the menu's
  `anchored()` takes `Corner::BottomLeft` at the input's top-left (its
  recorded window `bounds`) and its 6px spacing moves from `mt_1p5` to
  `mb_1p5`, so the menu ends just above the input. The canvas that records
  those bounds is now pinned with `top_0().left_0()`: unpinned, the
  absolute canvas sat after the input's padding, so its origin was ~9px
  right of the input's edge (its size, used for `Length::Auto` menu width,
  is unchanged). Upstream always laid the
  menu out below and `snap_to_window_with_margin` then pushed a menu near the
  bottom of the window back up over its own input. Keyboard navigation,
  Escape and the outside-click close are untouched. Native `chrome::dropdown`
  (New Agent's harness, model and access menus, at the bottom of the window)
  sets it. Regression test: native `composer_menus_open_above_their_pill`.
- Flip-down fallback for `menu_above`: the open menu's popup is measured by
  a canvas (`SelectState::menu_height`, zero until first drawn, notifying
  when it changes). The menu opens above unless that height is known not to
  fit above the input (8px window margin) and there is more room below; then
  it takes upstream's placement below.

Select focus and closing (`src/select.rs`):

- `Select::return_focus(FocusHandle)` (`SelectOptions::return_focus`,
  default `None`, upstream behavior). When set, a pick (the list delegate's
  `confirm`) or Escape (its `cancel`) focuses that handle instead of the
  Select itself. Both still focus after emitting `SelectEvent::Confirm`, so a
  subscriber can move focus elsewhere and win (native "Custom model…"
  focuses its exact-ID field). Outside-click closing does not move focus.
  Native `chrome::dropdown` passes the New Agent draft, so typing after a
  pick lands in the message. Regression test: native
  `composer_menu_picks_and_escape_give_typing_back_to_the_draft`.
- A Select rendered `disabled` while its menu is open closes the menu
  (`SelectState::dismiss`, the restore-the-highlight-and-close body shared
  with `on_blur`). Upstream's `disabled` only gated opening, so an open menu
  still accepted picks the application would refuse. Native test:
  `refused_composer_picks_put_the_drafts_choice_back`.
- `SelectState::is_open()`: read-only, for tests and callers.

Multi-line placeholders (`src/input/element.rs`, `layout_lines`, 2026-12-22):

- Each placeholder line is shaped with its own part of the text runs.
  Upstream passed the whole placeholder's runs to every line. Linux and macOS
  ignore the excess; DirectWrite slices the line by the run's length, so on
  Windows an empty input with a two-line placeholder panicked inside the
  window procedure and aborted the app (Settings → Providers → Claude, whose
  launch profile has one). Regression test: native
  `the_claude_tab_draws_a_profile_with_a_two_line_placeholder`,
  through the run-length assertion in gpui's test text system.

Long chats (`src/lazy_block.rs`, `src/text/`, 2026-12-22). `gpui::list` skips
whole items that are off screen but builds, lays out and paints a visible item
in full, so one reply many screens tall cost its full height on every frame:

- `LazyBlock` and `BlockHeights`: a child of a tall list item that remembers
  the height it was laid out at. While the list width, rem size, text style and
  mono font are unchanged it takes that room without being built, and is built
  during prepaint only where it meets the content mask. If the built height
  differs (an image loaded, a card was opened) it is corrected on the next
  frame; one device pixel is ignored, since layout rounds by position. Outside a `gpui::list` everything is built, as upstream.
- `TextView` renders its root blocks through it once the view is taller than
  400px. A view with a selection builds every block, so copying is complete.
  After a reparse the heights of the unchanged leading blocks are kept, so a
  streaming reply only measures its end.
- Retained views: GPUI drops an element's state on the first frame it is not
  drawn, so scrolling back or switching chats parsed and highlighted the text
  again on the UI thread. The parsed state of up to 64 views (512 KB of source)
  is kept, and used again only when its text is exactly the new text.
- Text and style are sent to the background parser only when they change, and
  the pause between parses grows to four times what the last parse took.
- `CodeBlock` keeps its combined syntax and link highlights between frames, and
  its equality compares the code (the unchanged-prefix check relies on it).

`parsed_while_drawing()` and `blocks_built()` are counters for tests. Native
tests: `apps/native/src/ui/tests/long_chat.rs`.

Estimated heights (`src/lazy_block.rs`, 2026-12-23). `BlockHeights::begin`
builds every block once to measure it, and all of them again after a change of
width. For the earlier parts of a switched conversation (hundreds of rows in
one list item) that froze the first draw and every step of a resize:

- `BlockHeights::begin_estimated` takes an `Estimate` per block instead. After
  a change of width a block's old height is its estimate. Only blocks that show
  are built, plus one typical block of each kind the first time, whose height
  corrects the guesses for the rest of its kind.
- A block that shows is measured before it is painted. When its guess was
  wrong, the column's `end()` element asks the list to lay out again in the
  same frame (`Window::relayout_list_item`), moved so that what the reader is
  on stays put. A guess that is wrong is therefore never painted.
- `begin` is unchanged, and `TextView` still uses it.

Selecting text (`src/text/inline.rs`, 2026-12-23): `caret_for_point` finds the
selected range in one walk over the lines. Upstream asked `TextLayout` for the
position of every character, and each answer started from the first line, so a
frame with a selection cost the square of a code block's length. Lines clearly
above the point are skipped whole. A wrapped line whose rows are not in reading
order (right-to-left text) still takes the old way. The rule for which character a point selects is
unchanged. Native tests: `apps/native/src/ui/tests/text_selection.rs`, with the
test counter `caret_chars_placed()`.

`text/marks.rs` adds the `TextMarks` global: while it is set, `Inline::paint`
paints a background behind every place its callback names, in every text view on
screen (the chat's find bar sets it). It can also collect where the marks were
painted, so the find bar can bring one inside a tall message into view.

`BlockHeights::above` gives the room the blocks before one take, to scroll to a
block that was never drawn.

`InputState::select_all_text` selects the whole field from code, so a field
that is opened again can be typed over.

Text set from code into an input without the focus no longer starts its cursor
blinking (`src/input/blink_cursor.rs`, 2026-12-30). Nothing ever stopped it, so
each such field redrew the whole window twice a second. Native test:
`text_set_in_a_field_without_the_focus_does_not_blink`.
