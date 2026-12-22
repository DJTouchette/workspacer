//! The composer's `/` menu: the selected session's commands and skills
//! (`slashCommands` on its snapshot), filtered by the token being typed.
//! Matching lives in `wks_native::sessions::slash_commands::slash_matches`; this is the list,
//! its highlighted row and the keys it takes while it is open.
//!
//! The menu owns Up, Down, Enter, Tab and Esc only while it shows rows (its
//! `SlashMenu` key context exists only then), so the busy composer's Tab
//! queue and Enter send are untouched the moment it closes. An IME
//! composition keeps those keys, and Enter on a draft that already is the
//! highlighted command sends it rather than inserting it again.
use super::*;
use wks_native::{
    sessions::slash_commands::SLASH_MENU_ROWS, sessions::slash_commands::SlashCommand,
    sessions::slash_commands::SlashGroup, sessions::slash_commands::slash_matches,
    sessions::slash_commands::slash_sections,
};

/// A menu row's height, fixed so the list's cap and scroll are in rows.
const ROW_HEIGHT: f32 = 26.;
/// The gap between rows.
const ROW_GAP: f32 = 2.;
/// A section label's height above the row that starts the section; the
/// first one has no gap to close above it.
const LABEL_HEIGHT: f32 = 26.;
const FIRST_LABEL_HEIGHT: f32 = 20.;
/// Rows drawn past each edge of the visible list, so a wheel flick never
/// shows a gap before the next frame fills it.
const OVERSCAN_ROWS: f32 = 4.;

/// Where each row sits in the menu's list. Every height is fixed (rows,
/// their gaps and section labels), so the list can draw only the rows near
/// its scroll position and still scroll a row into view by arithmetic: a
/// bare `/` lists up to `MAX_SLASH_COMMANDS` rows.
pub(in crate::ui) struct SlashLayout {
    /// Each row's top (its section label, when it starts one, first) and
    /// the label's height above it.
    children: Vec<(gpui::Pixels, gpui::Pixels)>,
    /// The whole list's height.
    total: gpui::Pixels,
}

impl SlashLayout {
    pub(in crate::ui) fn new(rows: usize, sections: &[(usize, String)]) -> Self {
        let mut children = Vec::with_capacity(rows);
        let mut top = gpui::Pixels::ZERO;
        for ix in 0..rows {
            let label = match sections.iter().any(|(row, _)| *row == ix) {
                false => gpui::Pixels::ZERO,
                true if ix == 0 => px(FIRST_LABEL_HEIGHT),
                true => px(LABEL_HEIGHT),
            };
            children.push((top, label));
            top += label + px(ROW_HEIGHT);
            if ix + 1 < rows {
                top += px(ROW_GAP);
            }
        }
        Self {
            children,
            total: top,
        }
    }

    /// Row `ix`'s span: from its section label (if any) to its bottom.
    fn span(&self, ix: usize) -> Option<(gpui::Pixels, gpui::Pixels)> {
        let (top, label) = *self.children.get(ix)?;
        Some((top, top + label + px(ROW_HEIGHT)))
    }

    /// Whether row `ix` is wholly visible at the top of a list `height` tall.
    pub(in crate::ui) fn on_first_screen(&self, ix: usize, height: gpui::Pixels) -> bool {
        self.span(ix)
            .is_some_and(|(_, bottom)| bottom <= height + gpui::px(0.5))
    }
}

impl Workspace {
    /// The rows the menu shows for the current draft; empty = shut.
    pub(in crate::ui) fn slash_menu(&self, cx: &App) -> Vec<SlashCommand> {
        if self.screen != Screen::Conversation || self.new_session {
            return Vec::new();
        }
        let Some(session) = self.selected_session() else {
            return Vec::new();
        };
        let draft = self.composer.read(cx).value();
        if self.extras.slash_dismissed.as_ref()
            == Some(&(session.id.to_string(), draft.to_string()))
        {
            return Vec::new();
        }
        slash_matches(&session.slash_commands, draft.as_ref())
            .into_iter()
            .cloned()
            .collect()
    }

    /// The highlighted row: it belongs to the draft it was moved on, so
    /// typing another character starts again from the first match.
    pub(in crate::ui) fn slash_highlight(&self, rows: usize, cx: &App) -> usize {
        match &self.extras.slash_cursor {
            Some(owner) if Some(owner) == self.slash_owner(cx).as_ref() => {
                owner.2.min(rows.saturating_sub(1))
            }
            _ => 0,
        }
    }

    /// The (session, draft) a highlight or a dismissal belongs to, with the
    /// highlight's row (0 when only the owner is wanted).
    fn slash_owner(&self, cx: &App) -> Option<(String, String, usize)> {
        let session = self.view.sessions.selected.clone()?;
        let draft = self.composer.read(cx).value().to_string();
        let ix = self.extras.slash_cursor.as_ref().map_or(0, |c| c.2);
        Some((session.to_string(), draft, ix))
    }

    /// An IME composition keeps its keys, as it keeps Enter and Tab.
    fn slash_composing(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.composer
            .update(cx, |input, cx| {
                gpui::EntityInputHandler::marked_text_range(input, window, cx)
            })
            .is_some_and(|range| !range.is_empty())
    }

    fn slash_move(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.slash_menu(cx).len();
        if rows == 0 || self.slash_composing(window, cx) {
            cx.propagate();
            return;
        }
        let current = self.slash_highlight(rows, cx) as isize;
        let next = (current + step).rem_euclid(rows as isize) as usize;
        self.slash_select(next, cx);
    }

    /// Highlight a row and scroll the list just enough to show it, with
    /// its section label when it starts one.
    fn slash_select(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.extras.slash_cursor = self
            .slash_owner(cx)
            .map(|(session, draft, _)| (session, draft, ix));
        let rows = self.slash_menu(cx);
        let draft = self.composer.read(cx).value().to_string();
        let layout = SlashLayout::new(rows.len(), &slash_sections(&rows, &draft));
        let height = self.extras.slash_list_height;
        if let Some((top, bottom)) = layout.span(ix)
            && height > gpui::Pixels::ZERO
        {
            let view = -self.extras.slash_scroll.offset().y;
            let view = if top < view {
                top
            } else if bottom > view + height {
                bottom - height
            } else {
                view
            };
            self.extras
                .slash_scroll
                .set_offset(gpui::point(gpui::Pixels::ZERO, -view));
        }
        cx.notify();
    }

    pub(in crate::ui) fn slash_up(
        &mut self,
        _: &SlashUp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.slash_move(-1, window, cx);
    }

    pub(in crate::ui) fn slash_down(
        &mut self,
        _: &SlashDown,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.slash_move(1, window, cx);
    }

    /// The highlighted row, unless the menu is shut or an IME composes.
    fn slash_pick(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<SlashCommand> {
        let rows = self.slash_menu(cx);
        if rows.is_empty() || self.slash_composing(window, cx) {
            return None;
        }
        let ix = self.slash_highlight(rows.len(), cx);
        rows.into_iter().nth(ix)
    }

    /// Tab on the open menu: put the highlighted command in the composer,
    /// followed by a space for its arguments.
    pub(in crate::ui) fn slash_accept(
        &mut self,
        _: &SlashAccept,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.slash_pick(window, cx) {
            Some(command) => self.slash_insert(&command, window, cx),
            None => cx.propagate(),
        }
    }

    /// Enter on the open menu inserts like Tab — except when the draft
    /// already IS the highlighted command (`/compact`), when Enter keeps its
    /// ordinary job (send, with Enter sending) instead of adding a space.
    pub(in crate::ui) fn slash_enter(
        &mut self,
        _: &SlashEnter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let draft = self.composer.read(cx).value().to_string();
        match self.slash_pick(window, cx) {
            Some(command) if command.insert != draft => self.slash_insert(&command, window, cx),
            _ => cx.propagate(),
        }
    }

    pub(in crate::ui) fn slash_insert(
        &mut self,
        command: &SlashCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = format!("{} ", command.insert);
        // A draft on its way that this command only begins like is replaced
        // whole, wherever the caret was: nothing of it is an addition.
        if self.composer.read(cx).value().trim_end() != command.insert {
            self.extras.composer_from = 0;
        }
        // Cleared then inserted, so the cursor ends after the command,
        // ready for its arguments (`set_value` leaves it at the start).
        self.composer.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.insert(text, window, cx);
        });
        self.extras.slash_cursor = None;
        self.composer.read(cx).focus_handle(cx).focus(window);
        cx.notify();
    }

    /// Esc: shut the menu for this draft; it reopens once the draft changes.
    pub(in crate::ui) fn slash_close(
        &mut self,
        _: &SlashClose,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.slash_menu(cx).is_empty() {
            cx.propagate();
            return;
        }
        self.extras.slash_dismissed = self
            .slash_owner(cx)
            .map(|(session, draft, _)| (session, draft));
        cx.notify();
    }

    /// What the open menu added to the composer layer's last measured
    /// height: itself and the composer's `gap_2` (0.5rem) above the input.
    /// The menu height measured in that same frame, not its latest, so the
    /// two never disagree while the menu opens or closes.
    pub(in crate::ui) fn slash_menu_footprint(&self, window: &Window) -> gpui::Pixels {
        match self.composer_layer_menu {
            height if height > gpui::Pixels::ZERO => height + window.rem_size() * 0.5,
            _ => gpui::Pixels::ZERO,
        }
    }

    /// The room a menu above the composer's input (the `/` or `#` menu)
    /// has for its list: what the window has left once the cards and the
    /// rest of the composer have theirs (the same top reserve as
    /// `dock_cards_budget`), less the menu's own frame (`pb_1`, its border)
    /// and the composer's `gap_2` above the input. Also the least the list
    /// keeps when the room is short: one `row`, and that only out of the
    /// strip of transcript the reserve keeps readable, never the title's
    /// rows above it.
    pub(in crate::ui) fn composer_menu_room(
        &self,
        row: gpui::Pixels,
        window: &Window,
    ) -> (gpui::Pixels, gpui::Pixels) {
        let viewport = window.viewport_size().height;
        let others = self.composer_dock_bounds.size.height - self.slash_menu_footprint(window);
        let frame = window.rem_size() * 0.75 + gpui::px(1.);
        let room = viewport - px(104.) - gpui::px(24.) - others - frame;
        let least = (room + gpui::px(24.)).min(row).max(gpui::Pixels::ZERO);
        (room, least)
    }

    /// The open menu, drawn inside the composer above the input: a list
    /// that scrolls past [`SLASH_MENU_ROWS`] rows (and shrinks before the
    /// dock's cards do), sectioned while browsing a bare `/`.
    pub(in crate::ui) fn render_slash_menu(
        &mut self,
        rows: Vec<SlashCommand>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let highlight = self.slash_highlight(rows.len(), cx);
        let draft = self.composer.read(cx).value().to_string();
        // A new draft lists from the top again.
        let owner = self
            .slash_owner(cx)
            .map(|(session, draft, _)| (session, draft));
        if self.extras.slash_scrolled_for != owner {
            self.extras.slash_scroll.set_offset(gpui::Point::default());
            self.extras.slash_scrolled_for = owner;
        }
        let sections = slash_sections(&rows, &draft);
        let layout = SlashLayout::new(rows.len(), &sections);
        // The menu takes what the window has left once the cards and the
        // rest of the composer have theirs (the same top reserve as
        // `dock_cards_budget`), up to its row cap. It yields when the room
        // is short: below the room it keeps at most one row, and that only
        // out of the strip of transcript the reserve keeps readable, never
        // the title's rows above it (a tall question card can leave the
        // menu almost nothing).
        let (room, least) = self.composer_menu_room(px(ROW_HEIGHT + ROW_GAP), window);
        let cap = px(SLASH_MENU_ROWS as f32 * (ROW_HEIGHT + ROW_GAP));
        let floor = px(2. * (ROW_HEIGHT + ROW_GAP));
        let fit = |room: gpui::Pixels| room.min(cap).max(least).min(layout.total);
        // While browsing, MCP servers whose first prompt is not wholly on
        // the list's first screen get a jump link, so `/` alone shows that
        // they exist.
        let hidden = |height: gpui::Pixels| -> Vec<(usize, String)> {
            sections
                .iter()
                .filter_map(|(row, _)| match rows[*row].group() {
                    SlashGroup::Mcp(server) if !layout.on_first_screen(*row, height) => {
                        Some((*row, server.to_owned()))
                    }
                    _ => None,
                })
                .collect()
        };
        let mut list_height = fit(room);
        let mut jumps = hidden(list_height);
        if !jumps.is_empty() {
            // The links' line comes out of the list, and only while the
            // list keeps its two rows; tighter, the rows win.
            let with_footer = room - px(ROW_HEIGHT);
            if with_footer >= floor {
                list_height = fit(with_footer);
                jumps = hidden(list_height);
            } else {
                jumps.clear();
            }
        }
        let footer = !jumps.is_empty();
        self.extras.slash_list_height = list_height;
        // Only the rows near the scroll position are drawn; spacers stand
        // in for the rest, so the scroll range is the whole list's.
        let view = (-self.extras.slash_scroll.offset().y)
            .min((layout.total - list_height).max(gpui::Pixels::ZERO))
            .max(gpui::Pixels::ZERO);
        let overscan = px(OVERSCAN_ROWS * (ROW_HEIGHT + ROW_GAP));
        let first = (0..rows.len())
            .find(|ix| {
                layout
                    .span(*ix)
                    .is_some_and(|(_, bottom)| bottom >= view - overscan)
            })
            .unwrap_or(rows.len());
        let end = (first..rows.len())
            .find(|ix| layout.children[*ix].0 > view + list_height + overscan)
            .unwrap_or(rows.len());
        let before = layout
            .children
            .get(first)
            .map_or(layout.total, |(top, _)| *top);
        // What follows the last drawn row, its gap included.
        let after = layout
            .children
            .get(end)
            .map_or(gpui::Pixels::ZERO, |(top, _)| {
                layout.total - *top + px(ROW_GAP)
            });
        let count = rows.len();
        let children: Vec<Div> = rows
            .into_iter()
            .enumerate()
            .skip(first)
            .take(end - first)
            .map(|(ix, command)| {
                let label_height = layout.children[ix].1;
                let row = self.render_slash_row(ix, command, ix == highlight, cx);
                let label = sections
                    .iter()
                    .find(|(row, _)| *row == ix)
                    .map(|(_, label)| label.clone());
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .when(ix + 1 < count && ix + 1 < end, |d| d.pb(px(ROW_GAP)))
                    .when_some(label, |d, label| {
                        d.child(
                            div()
                                .debug_selector(move || format!("slash-section-{ix}"))
                                .h(label_height)
                                .px_2()
                                .pb(px(2.))
                                .flex()
                                .items_end()
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child(label),
                        )
                    })
                    .child(row)
            })
            .collect();
        div()
            .debug_selector(|| "slash-menu".into())
            .relative()
            .flex()
            .flex_col()
            .pb_1()
            .border_b_1()
            .border_color(gpui::Hsla::from(rgb(p.border)).opacity(0.55))
            .child(chrome::measure(
                cx.entity().downgrade(),
                |this: &mut Self, bounds, _| {
                    let changed = this.extras.slash_menu_height != bounds.size.height;
                    this.extras.slash_menu_height = bounds.size.height;
                    changed
                },
            ))
            .child(
                div()
                    .id("slash-menu-list")
                    .debug_selector(|| "slash-menu-list".into())
                    .track_scroll(&self.extras.slash_scroll)
                    .overflow_y_scroll()
                    .h(list_height)
                    .flex()
                    .flex_col()
                    .child(div().flex_shrink_0().h(before))
                    .children(children)
                    .child(div().flex_shrink_0().h(after)),
            )
            .when(footer, |d| {
                d.child(
                    div()
                        .debug_selector(|| "slash-mcp-jumps".into())
                        .h(px(ROW_HEIGHT))
                        .px_2()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child("MCP prompts:")
                        .children(jumps.into_iter().map(|(row, server)| {
                            div()
                                .id(SharedString::from(format!("slash-jump-{server}")))
                                .debug_selector({
                                    let server = server.clone();
                                    move || format!("slash-jump-{server}")
                                })
                                .cursor_pointer()
                                .text_color(rgb(p.accent))
                                .hover(|d| d.underline())
                                .child(server)
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.slash_select(row, cx)),
                                )
                        })),
                )
            })
    }

    /// One row: an MCP prompt reads `demo: greet` (server muted), anything
    /// else its inserted text; the description beside it.
    fn render_slash_row(
        &self,
        ix: usize,
        command: SlashCommand,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let p = self.palette();
        let primary = rgb(if selected { p.accent } else { p.text });
        let label = match command.mcp() {
            Some((server, prompt)) => div()
                .flex()
                .child(div().text_color(rgb(p.muted)).child(format!("{server}: ")))
                .child(div().text_color(primary).child(prompt.to_owned())),
            None => div().text_color(primary).child(command.insert.clone()),
        };
        let description = command.description.clone();
        let raw = command
            .mcp()
            .map(|_| SharedString::from(command.insert.clone()));
        div()
            .id(("slash-item", ix))
            .debug_selector(move || format!("slash-item-{ix}"))
            .h(px(ROW_HEIGHT))
            .px_2()
            .rounded_md()
            .cursor_pointer()
            .when(selected, |d| d.bg(rgb(p.selected)))
            .hover(|d| d.bg(rgb(p.selected)))
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .text_size(px(scale::META))
            .child(label.flex_shrink_0())
            .when(!description.is_empty(), |d| {
                d.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(p.muted))
                        .child(description),
                )
            })
            // The friendly label hides the invocable name; hovering shows it.
            .when_some(raw, |d, raw| {
                d.tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(raw.clone()).build(window, cx)
                })
            })
            .on_click(
                cx.listener(move |this, _, window, cx| this.slash_insert(&command, window, cx)),
            )
    }
}
