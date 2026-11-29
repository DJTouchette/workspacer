//! The composer's `/` menu: the selected session's commands and skills
//! (`slashCommands` on its snapshot), filtered by the token being typed.
//! Matching lives in `wks_native::model::slash_matches`; this is the list,
//! its highlighted row and the keys it takes while it is open.
//!
//! The menu owns Up, Down, Enter, Tab and Esc only while it shows rows (its
//! `SlashMenu` key context exists only then), so the busy composer's Tab
//! queue and Enter send are untouched the moment it closes. An IME
//! composition keeps those keys, and Enter on a draft that already is the
//! highlighted command sends it rather than inserting it again.
use super::*;
use wks_native::model::{SLASH_MENU_ROWS, SlashCommand, SlashGroup, slash_matches, slash_sections};

/// A menu row's height, fixed so the list's cap and scroll are in rows.
const ROW_HEIGHT: f32 = 26.;
/// The gap between rows.
const ROW_GAP: f32 = 2.;

impl Workspace {
    /// The rows the menu shows for the current draft; empty = shut.
    pub(super) fn slash_menu(&self, cx: &App) -> Vec<SlashCommand> {
        if self.screen != Screen::Conversation || self.new_session {
            return Vec::new();
        }
        let Some(session) = self.selected_session() else {
            return Vec::new();
        };
        let draft = self.composer.read(cx).value();
        if self.extras.slash_dismissed.as_ref() == Some(&(session.id.clone(), draft.to_string())) {
            return Vec::new();
        }
        slash_matches(&session.slash_commands, draft.as_ref())
            .into_iter()
            .cloned()
            .collect()
    }

    /// The highlighted row: it belongs to the draft it was moved on, so
    /// typing another character starts again from the first match.
    pub(super) fn slash_highlight(&self, rows: usize, cx: &App) -> usize {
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
        let session = self.view.selected.clone()?;
        let draft = self.composer.read(cx).value().to_string();
        let ix = self.extras.slash_cursor.as_ref().map_or(0, |c| c.2);
        Some((session, draft, ix))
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

    /// Highlight a row and scroll the list just enough to show it (one
    /// child per row, its section label riding inside it).
    fn slash_select(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.extras.slash_cursor = self
            .slash_owner(cx)
            .map(|(session, draft, _)| (session, draft, ix));
        self.extras.slash_scroll.scroll_to_item(ix);
        cx.notify();
    }

    pub(super) fn slash_up(&mut self, _: &SlashUp, window: &mut Window, cx: &mut Context<Self>) {
        self.slash_move(-1, window, cx);
    }

    pub(super) fn slash_down(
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
    pub(super) fn slash_accept(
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
    pub(super) fn slash_enter(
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

    pub(super) fn slash_insert(
        &mut self,
        command: &SlashCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = format!("{} ", command.insert);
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
    pub(super) fn slash_close(&mut self, _: &SlashClose, _: &mut Window, cx: &mut Context<Self>) {
        if self.slash_menu(cx).is_empty() {
            cx.propagate();
            return;
        }
        self.extras.slash_dismissed = self
            .slash_owner(cx)
            .map(|(session, draft, _)| (session, draft));
        cx.notify();
    }

    /// What the open menu adds to the composer's measured height: itself
    /// and the composer's `gap_2` (0.5rem) above the input.
    pub(super) fn slash_menu_footprint(&self, window: &Window) -> gpui::Pixels {
        match self.extras.slash_menu_height {
            height if height > gpui::Pixels::ZERO => height + window.rem_size() * 0.5,
            _ => gpui::Pixels::ZERO,
        }
    }

    /// The open menu, drawn inside the composer above the input: a list
    /// that scrolls past [`SLASH_MENU_ROWS`] rows (and shrinks before the
    /// dock's cards do), sectioned while browsing a bare `/`.
    pub(super) fn render_slash_menu(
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
        let section_at = |ix: usize| {
            sections
                .iter()
                .find(|(row, _)| *row == ix)
                .map(|(_, label)| label.clone())
        };
        // While browsing, MCP servers whose prompts start below the first
        // screen get a jump link, so `/` alone shows that they exist.
        let jumps: Vec<(usize, String)> = sections
            .iter()
            .enumerate()
            .filter_map(|(labels_before, (row, _))| {
                let SlashGroup::Mcp(server) = rows[*row].group() else {
                    return None;
                };
                (row + labels_before >= SLASH_MENU_ROWS).then(|| (*row, server.to_owned()))
            })
            .collect();
        let footer = !jumps.is_empty();
        // The menu takes what the window has left once the cards and the
        // rest of the composer have theirs (the same top reserve as
        // `dock_cards_budget`), up to its row cap, never under two rows.
        let viewport = window.viewport_size().height;
        let others = self.composer_dock_bounds.size.height - self.slash_menu_footprint(window);
        let overhead = px(8.) + if footer { px(ROW_HEIGHT) } else { px(0.) };
        let room = viewport - px(104.) - gpui::px(24.) - others - overhead;
        let cap = px(SLASH_MENU_ROWS as f32 * (ROW_HEIGHT + ROW_GAP));
        let floor = px(2. * (ROW_HEIGHT + ROW_GAP));
        let list_height = room.min(cap).max(floor);
        let children: Vec<Div> = rows
            .into_iter()
            .enumerate()
            .map(|(ix, command)| {
                let row = self.render_slash_row(ix, command, ix == highlight, cx);
                match section_at(ix) {
                    Some(label) => div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .debug_selector(move || format!("slash-section-{ix}"))
                                .px_2()
                                .pt(px(if ix == 0 { 0. } else { 6. }))
                                .pb(px(2.))
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child(label),
                        )
                        .child(row),
                    None => div().child(row),
                }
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
                    .max_h(list_height)
                    .flex()
                    .flex_col()
                    .gap(px(ROW_GAP))
                    .children(children),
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
