---
title: Native design system: palette, tokens, custom themes, gallery
tags: [native, gpui, theme, design-system, custom-themes]
related_paths:
  - "apps/native/src/shell/appearance.rs"
  - "apps/native/src/ui/kit/tokens.rs"
  - "apps/native/src/ui/kit/chrome.rs"
  - "apps/native/src/ui/shell/theme_editor.rs"
  - "apps/native/src/ui/kit/design_system.rs"
  - "apps/native/DESIGN_SYSTEM.md"
owner: Damien Touchette
last_reviewed: 2026-11-06
---

# Native design system

## Overview
The GPUI client's look has three layers: the `Palette` (colors + surface radii, built-in
`Appearance` or a user `CustomTheme`), theme-independent tokens in `src/ui/kit/tokens.rs`
(`scale`, `icon_size`, `radius`, `control`, `chat`, `alpha`), and shared components in
`chrome.rs` / `Workspace::button*`. `apps/native/DESIGN_SYSTEM.md` is the human guide;
`Screen::DesignSystem` (`g y`, Settings → Custom themes) renders it live.

## Gotchas
- Read colors with `Workspace::palette()`; `self.appearance.palette()` ignores the
  active custom theme. With a custom theme active, `self.appearance` is the built-in it
  *reads like* (syntax colors, light/dark mode), not what is drawn.
- `tokens_are_used_instead_of_literals` scans `src/ui` source text: numeric
  `text_size(px(`, `rounded(px(`, `tonal(p, ` and icon/svg `.size(px(` fail the build.
  Layout box sizes (`div().size(px(28.))`) and `#[cfg(test)]` tails are not checked.
- The transcript's measures (`chat::` and `scale::` in `tokens.rs`) are also the phone's:
  `scripts/gen-mobile-tokens.py` writes them to `/m-next`'s `tokens.css`, and `--check` fails
  on drift. After changing either, run it and `scripts/check-mobile-next-assets.mjs --write`.
- `scripts/chat-states/` draws every transcript state (`states.mjs`) from a made-up hub, on the
  phone page (`phone.mjs`) and the native app (`native.py`): compare two builds with it.
- Settings: an `Entry`'s category is its `S::` tag, but its card and order come from the
  id table in `SettingsSection::groups` (`settings.rs`). An unlisted id falls into an "Other"
  card and fails `every_setting_belongs_to_a_group_of_its_category`. Category order and the
  provider tabs' position are also hard-coded in `scripts/windows-settings-smoke.ps1`.
- Custom themes persist only changed colors in `native-custom-themes.json`; the
  editor's hex fields resync through `InputEvent::Change`, and an unchanged parse is a
  no-op, which is what prevents a feedback loop.
- `smoke.py` drives screens with two-key `g <x>` chords; very large software-rendered
  windows can miss the chord timeout. Use `--wheel N` at normal size to reach lower content.
- A long chat's list builds only the items on screen, but each of those in full, on every
  frame (any notify redraws the whole Workspace). Anything long *inside* an item, a page or
  a small scrolling panel must skip its own hidden parts: `kit::fixed_rows` for rows of one
  height (diffs), `gpui_component::LazyBlock` inside a `gpui::list` item (it needs the list's
  width), or a `gpui::list` of its own (the History page). `overflow_y_scroll` alone draws
  everything. `ui/tests/heavy_chat.rs` measures and pins these.
- `simulate_input("a")` in GPUI tests sends three keystrokes, two of them empty, and draws
  for each; use `simulate_keystrokes` to time or count frames per key.
- Anything in the chat that is sized by the room it has uses `Workspace::chat_size` /
  `chat_fit` (`conversation/chat_room.rs`), not `window.viewport_size()`: a chat that shares
  the window goes by its own column. Pages, sheets and menus stay window-sized. A position
  taken from a mouse event is in window coordinates; subtract the workspace's origin, or use
  `gpui::anchored()`.
- In GPUI tests `debug_bounds` keeps the last bounds of an element that is no longer drawn:
  call `window.clear_debug_bounds()` and redraw before asserting that something is gone.
- A chat beside the first one is a second `Workspace` with `Role::SideChat`
  (`conversation/side_chat.rs`, which has the table of what each side owns). Code that belongs
  to the window checks `owns_window()`, and a side chat hands such work over with
  `ask_window`: updating the window's workspace directly panics when that one is drawing it.
  A new action goes on one of the lists in `ui/tests/side_chat.rs`. An action a side chat
  passes on (`cx.propagate()`) reaches the window's handlers too, so chat actions are
  registered through `chat_action`, which skips the first chat then.
- Which shell belongs to which session is one list per window (`ui/sessions/shells.rs`). A
  connection that hears of a shell from another chat gets `Command::Track`, which also keeps
  that shell's row off its session list. Its own late answer about the shell before is not news
  (`Known::ended`: shell ids are never used again).
