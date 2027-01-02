# Workspacer Native Design System

How the GPUI client looks and how to build UI that stays consistent with it. When you
add or touch a screen, use what is here; when you make a deliberate exception, write it
down in this file.

The live reference is in the app: **Settings → Custom themes → Design system** (or `g y` in
Normal mode). It draws every token and component below with the real helpers, in the
active theme, so it is also the preview for a custom theme.

![Design system gallery, Dark](docs/ui-design-system-dark.png)

## The three layers

| Layer | Where | Changes with theme? |
|---|---|---|
| **Palette** — colors and the three surface radii | `src/shell/appearance.rs` (`Palette`, built-ins, `CustomTheme`) | Yes: built-in or custom |
| **Tokens** — type, icon sizes, small radii, control heights, washes | `src/ui/kit/tokens.rs` | No |
| **Components** — buttons, cards, notices, page frame | `src/ui/kit/chrome.rs`, `Workspace::button*` in `src/ui.rs`, `segmented` in `src/ui/shell/settings.rs` | Inherit both |

Rule of thumb: **name a role, never a value.** `rgb(p.muted)`, not `rgb(0x92979f)`;
`px(scale::META)`, not `px(12.)`; `self.button(..)`, not a hand-built div with a bg.

## 1. Color (palette roles)

Read the palette with `self.palette()` (never `self.appearance.palette()` — that skips
the active custom theme).

| Group | Roles | Use |
|---|---|---|
| Surfaces | `chat`, `base`, `surface`, `selected`, `border`, `user` | Conversation/page background, chrome (sidebar), raised cards, chosen row + hover, dividers, your message bubble |
| Text | `text`, `prose`, `muted`, `disabled` | Titles → body copy → descriptions → timestamps/unavailable. Hierarchy is color, not size |
| Accent | `accent`, `primary`, `primary_hover`, `primary_pressed`, `on_primary` | Links/focus/active choice; the one primary action and its states |
| Status | `success`, `warning`, `error`, `busy` | Done · needs you · failed/destructive · agent working |
| Code | `code_inline`, `code_block`, `code_header`, `selection`, `shadow` | Code surfaces, translucent selection (`0xRRGGBBAA`), floating shadow |

Tonal fills (a wash of `text` that works on any surface) go through
`chrome::tonal(p, alpha::…)`; status washes use the same `alpha::TONE*` steps over the
status color.

Small text on the sidebar or a selected row goes through `p.legible(role, fill)`: the role's
color where that reads at 4.5:1 on `fill`, else with just enough `text` in it. A sidebar row's
times, states and model names do; `disabled` and some status colors alone are too faint there.

Exceptions (do not "fix"): `CLAUDE_CLAY` for the Claude mark (brand color); the Windows
caption close button's `0xc42b1c` hover (platform convention); syntax colors in
`syntax.rs` (per-theme tables).

## 2. Type (`scale::`)

| Token | px | Use |
|---|---|---|
| `TITLE` / `TITLE_SHORT` | 22 / 18 | Page title (`page_header` picks by window height) |
| `SUBTITLE` | 18 | A section's title inside a page (Settings category) |
| `HEADING` | 15 | Card and section headings |
| `LABEL` | 14 | Row titles: sessions, preferences, questions |
| `BODY` | 13 | Body copy, field values |
| `META` | 12 | Descriptions, notices, **button labels** |
| `CAPTION` | 11 | Chips, hints, dense metadata |
| `OVERLINE` | 10 | Uppercase overlines (`overline()`) |

Chat prose is the exception: it follows Settings → Appearance → Conversation text size.

## 3. Icons (`icon_size::`)

Pair an icon with the text beside it: `XS` 11 (captions/chips) · `SM` 12 (quiet buttons,
metadata) · `MD` 13 (button icons, notice tones) · `LG` 14 (navigation rows, title
actions) · `XL` 16 (standalone header icons) · `HERO` 20 (empty states). Brand marks use
`provider_mark` / `provider_glyph` / `brand_badge`. The assistant's own mark is
`assistant_mark`: a peacock feather whose quill curls into a J.

## 4. Shape

Surfaces take their radius from the palette, so a custom theme's **Corners** setting
(Crisp 6/8/12 · Soft 12/16/24 · Round 16/20/28) reshapes everything together:

- `p.control_radius` — buttons, rows, fields
- `p.panel_radius` — `card()`, settings groups, tiles; in the chat, your message's bubble
  and every `chat_card`
- `p.composer_radius` — the composer
- `rounded_full()` — pills: composer actions, icon buttons, status badges, segmented groups

Small marks inside those use `radius::HAIRLINE` (1), `MARK` (3), `TAG` (4), `BADGE` (8),
and a segmented group that may wrap uses `radius::SEGMENTED_GROUP`.

## 5. Spacing

GPUI's helpers are the scale: `gap_1`/`p_1` = 4 px, `_2` = 8, `_3` = 12, `_4` = 16,
`_5` = 20, `_6` = 24, `_8` = 32. Cards pad `p_4`; stacked cards and page sections gap
`gap_4`–`gap_5`; a label above its control gaps `gap_1`/`gap_2`.

### The transcript

`chat::` holds its measures, and `/m-next` draws with the same ones: they reach its
`tokens.css` (`--wks-chat-*`, next to the type scale) through
`scripts/gen-mobile-tokens.py`, and a check fails when the two drift. Change them there,
then regenerate.

| Token | px | Use |
|---|---|---|
| `PAD_X` / `PAD_Y` | 14 / 8 | Inside your message's bubble |
| `META_HEIGHT` | 22 | The line under a message, as tall as its actions |
| `META_GAP_ABOVE` / `META_GAP_BELOW` | 2 / 4 | Around that line: it belongs to what is above it |

- **One left edge.** Replies, cards and quiet lines start where the composer does.
- **Your message** is as wide as its words, up to 85%, at the right edge. No name on it:
  the side says whose it is. Its words stay as typed; only closed code fences, opening
  quotes and attachments are drawn as what they are.
- **The line under a message** has its time, reactions and actions: at the right under
  yours, at the left under a reply. Actions appear under the pointer and move nothing.
- **A quiet line starts with its words** ("Worked for 4 min", "Thought for 9s", "Task list
  updated"); its arrow or spinner comes after them.
- **Every card** has the `chat_card` surface.

## 6. Components

| Need | Use | Notes |
|---|---|---|
| The view's main action | `primary_button` | One per view. 32 px (`control::HEIGHT`) |
| Other actions | `button` | Tonal secondary, same height; long hub labels wrap |
| Stop/remove | `danger_button` | Error wash; never the primary |
| Header/inline action with icon | `quiet_button` | No fill at rest |
| Composer action | `pill_button` | 32 px pill, primary or tonal |
| Icon-only | `icon_button` / `primary_icon_button` | 28 px (`control::HEIGHT_SM`), always a tooltip |
| Action on a message or chat card | `message_icon_button` | 22 px (`control::HEIGHT_XS`), shown under the pointer. The phone keeps 44 px to tap |
| Small enumeration | `segmented` / `segmented_enabled` | 28 px options |
| Model, thinking level and access | `launch::model_menu` | One tonal pill (New Agent's composer; the title's model chip on a session) opening one popover toward the room: a rail (Favorites, each harness), searchable model rows with a star and the `Ctrl/⌘ 1–9` favorite shortcuts, a Thinking level / Context window column, and access in the footer. Escape or an outside click closes it. On a session it offers only the session's harness and applies each pick live |
| On/off preference | `Switch` (gpui-component) | |
| Raised group | `chrome::card(p)` | |
| Card in the chat | `chrome::chat_card(p)` | Tool activity, receipts, changes, wakes, updates, sub-agents |
| What the agent made or attached | `conversation::made` | A board, pull request, ticket or agent the engine names in the chat. Icon, name, a `CAPTION` line of what happened then, and after it how it stands now, in its colour, only where the app follows it. One button, Open: inside the app when it has a page for it, else on the web. Something only mentioned has no card |
| Moving through a long chat | `conversation::turn_rail` | One mark per message you sent, in the chat's left gutter: `disabled` out of view, `text` in view, `accent` under the pointer. Its card waits 120 ms, so crossing it flashes nothing. One canvas painted after the list: add to what it paints, not elements per turn |
| Where a day, or what is unseen, starts | `conversation::lines` | One line, `chat::MARKER_HEIGHT` high, with `CAPTION` words. A day stands in the middle of its rule, in `border` and `muted`; what is unseen at the right end, in `accent`, its rule at `alpha::RULE`. Where both start it is one line, "Today · 3 new", at the right end. Drawn inside the row it stands over, so rows keep their list indices |
| Files a turn changed | `changes_card` | One line closed (count, `+a −d`, a five-mark bar); open, one row per file, name before folder. Same surface as the tool activity cards. A turn with no recording lists what the engine told of in the chat, without counts (`conversation::turn_files`). A file no tool call names reads "changed during this turn", `muted` |
| What the agent waits on | `render_decision_in_chat` | The question or approval card, last in the chat, never over the composer (the dock takes it only when there is no chat to end, or a subagent is open). `render_waiting_pill` leads back to it when it is out of view |
| Chats side by side | `conversation::split` | Each chat keeps its own title row and composer. The one in use has a thin `accent` line on top; the others have none and are never dimmed. A 1 px `border` divider, its hit area wider. No chat under 400 px: the sidebar becomes its rail first, then one chat shows under a strip of names. One panel (file, browser, tasks) at the window's edge, never one per chat |
| A split in the sidebar | `render_split_rows` | Their heading folds them, and in a low window they take at most a fifth of its height, so the sessions keep theirs; past four, the rail counts the rest. One bordered row, a segment for each chat with its status dot; the chat in use reads in `text`, `SEMIBOLD`. Sessions shown beside it are washed with `alpha::TONE` in the list; the rail marks only the one in use |
| An agent's browser at work | `render_browser_chip`, `sidebar_browser_mark` | A quiet entry, never a pane that opens itself: `busy` dot while the agent drives, `warning` and "asks" while a site waits on you |
| Where an agent acted | `ui::browser::page::agent_pointer` | Pointer in `accent` with one ring that grows and fades; no ring with reduced motion. Live page and player draw the same one |
| What was decided | `conversation::decisions` | A question set or plan: a receipt that opens. A permission: `decision_chip` on its tool row, `muted`; a denial: the chip in `error` with its note, in view even in closed work (`decision_line`). Never says who decided |
| The machine is overloaded | `topology::overload` | A card under the sidebar search with a `warning` border, and a mark in the rail: what is short, the heaviest agents with their use, Stop for each (a window under 700 px leaves the agents to the Hosts page). Stop asks in place, and nothing is stopped without that click. "Not now" closes it until the next overload |
| Status line | `chrome::notice_line(text, Tone, p)` | `Tone` picks color *and* icon; `notice_tone` classifies hub text |
| A 0–100% metric over time | `sparkline::sparkline` | Fixed scale, so graphs compare; gaps where unknown. `accent` while normal, `warning`/`error` for its state, with the state also in words beside the name |
| Page | `page_view` + `page_header` | Back action, overline, title, description, trailing actions |
| Page with parts that stay put | `page_fixed` | Settings: the title, search and category rail stay while the cards scroll |
| Settings row | `Entry` in `settings.rs` | `Layout::Row` or `Layout::Block`. List its id in `SettingsSection::groups`, which sets its card, order and where it is saved (this device or the hub); a test fails for one left out |
| Shortcut hint | `keycap` | |

All interactive controls go through `chrome::interactive_control`, which reserves the
2 px focus ring (keyboard-only) so focus never shifts layout. A right-click menu of the sidebar
holds the keyboard while it is open (`sessions::menu_keys`): build its list with
`with_menu_keys` and its rows with `menu_stop`.

### Sidebar controls

The sidebar keeps few controls in view, and the collapsed rail keeps the same ones in
the same order:

| Place | Holds | Controls |
|---|---|---|
| Header | Window chrome only | Collapse |
| Search row | The sidebar's one action, tonal so it stands apart | New session |
| Status line | Shown only when there is something to say | Connection label · Update |
| Footer | The Workspace menu and Settings | Workspace · Settings |

Every destination (All projects, Session history, Jobs, Hosts) is a labelled
row in the **Workspace** menu, not an icon of its own: places visited now and then read
better as words than as a row of icons to memorise. A new destination is a new row in
`nav_destinations()`; a new status joins the status line. The menu button reads
as selected while one of its pages is open.

## 7. Custom themes

**Settings → Custom themes** forks the theme in use into an editable copy:

![Custom theme editor](docs/ui-custom-theme-editor.png)

- Every palette role above is editable as hex (`#rrggbb`; Selection takes `#rrggbbaa`);
  changes apply as you type. Corners set all three radii at once.
- Only changed colors are stored (`native-custom-themes.json`, beside
  `native-theme.json`), so a role added to built-ins later still gets a value.
- **Readability** runs the same contrast floors the built-in themes are tested against
  (`appearance::contrast_checks`) and lists any pair that falls short.
- Syntax colors and the component library's light/dark mode follow the base theme, or
  Dark/Light if your edits flip the conversation surface's brightness.
- Picking a built-in deactivates the custom theme; deleting the active one returns to its base.

Adding a palette role is a three-place change: the `Palette` field and every built-in
in `appearance.rs`, `TOKENS` (so the editor and gallery list it), and `Palette::get`/`slot`.

## 8. Keeping it consistent

- `tokens::tests::tokens_are_used_instead_of_literals` fails when `src/ui` (outside
  `tokens.rs` and tests) writes a numeric font size, icon size, corner radius or
  `tonal(p, <number>)`. Add a token (and a row here) instead of a literal.
- Built-in palettes are held to contrast floors in `appearance.rs` tests; custom themes
  show the same checks live.
- Capture a screen in any theme (including a custom one) with `scripts/smoke.py`:

```sh
python3 scripts/smoke.py --binary target/debug/wks-native --screen design --no-input --output design.png
python3 scripts/smoke.py --binary target/debug/wks-native --screen design --no-input --wheel 20 \
  --custom-themes my-themes.json --output design-controls.png
```

![Controls in a custom theme](docs/ui-design-system-controls-custom.png)
