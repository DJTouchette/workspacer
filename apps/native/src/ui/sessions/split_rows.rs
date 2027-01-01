//! The sidebar's splits: a row for each one kept, above the sessions, which
//! stay in the list as they were. A row has a segment for each of its chats;
//! a click opens the split on that chat.
use super::session_menu::{
    MENU_MAX_WIDTH, menu_closer, menu_divider, menu_layer, menu_row, menu_surface,
};
use super::*;
use gpui::{AnyElement, MouseButton, Pixels, Point};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::tooltip::Tooltip;
use wks_native::kernel::sidebar::mark::Mark;
use wks_native::shell::splits::Split;

/// The rows' room at most; more of them scroll. In a low window it is a share
/// of the height, so that the sessions below keep theirs.
const MAX_HEIGHT: f32 = 240.;
const MAX_SHARE: f32 = 0.2;
/// How many the rail shows; the full sidebar lists them all.
const RAIL_MOST: usize = 4;
const RAIL_MARK: f32 = 30.;
const NAME_MOST: usize = 80;

#[derive(Default)]
pub(in crate::ui) struct SplitRows {
    /// Only the heading shows.
    folded: bool,
    scroll: gpui::ScrollHandle,
    /// The open split last scrolled to, and how high the rows were then.
    revealed: Option<(u64, Pixels)>,
    room: f32,
    menu: Option<(u64, Point<Pixels>)>,
    naming: Option<Naming>,
}

struct Naming {
    id: u64,
    input: Entity<InputState>,
    _events: gpui::Subscription,
}

/// How a chat of the open split is marked in the session list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum OnScreen {
    /// The one in use.
    InUse,
    /// Beside it.
    Beside,
    No,
}

impl Workspace {
    /// Where `session`'s conversation is on the screen, or its subagent
    /// `agent`'s. A viewed subagent owns the highlight, not its parent.
    /// Without a split, what is open is in use.
    pub(in crate::ui) fn on_screen_as(
        &self,
        session: &str,
        agent: Option<&str>,
        cx: &App,
    ) -> OnScreen {
        let views = |child: Option<&wks_native::controller::ChildTarget>| {
            let child = child.filter(|child| child.parent == *session);
            child.map(|child| child.agent.as_str()) == agent
        };
        if let Some(chat) = self.chat_in_window(session) {
            return match views(chat.read(cx).view.sessions.child.as_ref()) {
                true => OnScreen::Beside,
                false => OnScreen::No,
            };
        }
        let child = self.view.sessions.child.as_ref();
        let child = child.filter(|_| self.navigation_selected.is_none());
        let Some(split) = self.open_split() else {
            let open = self
                .navigation_selected
                .as_ref()
                .or(self.view.sessions.selected.as_ref());
            return match open.is_some_and(|id| id.as_str() == session) && views(child) {
                true => OnScreen::InUse,
                false => OnScreen::No,
            };
        };
        let Some(ix) = split.place(session) else {
            return OnScreen::No;
        };
        let shown = match self.side_showing(session) {
            Some(chat) => views(chat.read(cx).view.sessions.child.as_ref()),
            None => views(child),
        };
        match (shown, ix == split.active) {
            (false, _) => OnScreen::No,
            (true, true) => OnScreen::InUse,
            (true, false) => OnScreen::Beside,
        }
    }

    fn split_session(&self, id: &str) -> Option<&Session> {
        let mut roster = self.view.sessions.roster.iter();
        roster.find(|session| session.id.as_str() == id)
    }

    fn split_chat_title(&self, id: &str) -> String {
        self.split_session(id)
            .map_or_else(|| "Session".to_owned(), |s| self.session_title(s))
    }

    /// Its name, else its chats' names.
    pub(in crate::ui) fn split_title(&self, split: &Split) -> String {
        split.name.clone().unwrap_or_else(|| {
            let titles: Vec<_> = split
                .chats
                .iter()
                .map(|c| self.split_chat_title(c))
                .collect();
            titles.join(" | ")
        })
    }

    /// The splits the sidebar lists: with a search or a filter on, those
    /// with a chat that it lists, or a name that matches.
    fn listed_splits(&self, cx: &App) -> Vec<Split> {
        if !self.splits_on() {
            return Vec::new();
        }
        let all = self.kept_splits().all.clone();
        let query = self.search.read(cx).value().trim().to_lowercase();
        let filtered = self.project_filter.is_some() || self.host_filtered();
        if all.is_empty() || (query.is_empty() && !filtered) {
            return all;
        }
        let listed: Vec<&str> = self
            .visible_sessions(cx)
            .into_iter()
            .map(|ix| self.view.sessions.roster[ix].id.as_str())
            .collect();
        let named = |split: &Split| {
            let name = split.name.as_deref().unwrap_or_default().to_lowercase();
            !query.is_empty() && !filtered && name.contains(&query)
        };
        let has = |split: &Split| {
            split
                .chats
                .iter()
                .any(|chat| listed.contains(&chat.as_str()))
        };
        let all = all.into_iter();
        all.filter(|split| named(split) || has(split)).collect()
    }

    /// What needs noticing about a chat, as its row and the rail say it.
    pub(in crate::ui) fn split_chat_color(&self, session: Option<&Session>, p: Palette) -> u32 {
        let Some(session) = session.filter(|_| self.view.shell.connected) else {
            return p.disabled;
        };
        if self.unreachable(session) {
            return p.disabled;
        }
        if let Some(mark) = self.row_mark(session).filter(|m| *m != Mark::Working) {
            return tone_color(mark.tone(), p);
        }
        match self.status_of(session, p).1 {
            color if color == p.success || color == p.muted => p.disabled,
            color => color,
        }
    }

    /// The Undo for chats that were just separated, below the list.
    pub(in crate::ui) fn render_separate_undo(&self, cx: &mut Context<Self>) -> Option<Div> {
        let title = self.split_title(self.separated()?);
        let undo = self
            .quiet_button("split-undo-button", "Undo", IconName::Undo, true)
            .debug_selector(|| "split-undo-button".into())
            .on_click(cx.listener(|this, _, window, cx| this.undo_separate(window, cx)));
        Some(
            super::archive::undo_offer(format!("Separated {title}."), undo, self.palette())
                .debug_selector(|| "split-undo".into()),
        )
    }

    /// The same in the collapsed rail.
    pub(in crate::ui) fn render_separate_undo_rail(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        self.separated()?;
        Some(
            self.icon_button(
                "split-undo-rail",
                "Undo Separate chats",
                IconName::Undo,
                true,
            )
            .debug_selector(|| "split-undo-rail".into())
            .on_click(cx.listener(|this, _, window, cx| this.undo_separate(window, cx))),
        )
    }

    /// The section above the sessions; nothing without a split.
    pub(in crate::ui) fn render_split_rows(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let splits = self.listed_splits(cx);
        if splits.is_empty() {
            return None;
        }
        // Once, as it opens: then the section scrolls freely.
        let room = MAX_HEIGHT.min(unzoom(window.viewport_size().height) * MAX_SHARE);
        // Measured when last drawn: a new height is there in the next frame.
        let height = self.split_rows.scroll.bounds().size.height;
        if self.split_rows.room != room {
            self.split_rows.room = room;
            cx.on_next_frame(window, |_, _, cx| cx.notify());
        }
        let open = self.open_split().map(|open| (open.id, height));
        if !self.split_rows.folded && self.split_rows.revealed != open {
            let id = open.map(|open| open.0);
            if let Some(at) = splits.iter().position(|split| Some(split.id) == id) {
                self.split_rows.scroll.scroll_to_item(at);
            }
            self.split_rows.revealed = open;
        }
        let p = self.palette();
        let count = splits.len();
        let folded = self.split_rows.folded;
        let rows = splits.iter().map(|split| self.render_split_row(split, cx));
        let rows: Vec<_> = rows.collect();
        Some(
            div()
                .debug_selector(|| "sidebar-splits".into())
                .flex_shrink_0()
                .pb_2()
                .child(
                    div()
                        .px_4()
                        .pb_1()
                        .flex()
                        .text_size(px(scale::OVERLINE))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.muted))
                        .child(
                            self.section_toggle("SPLITS", count, folded)
                                .debug_selector(|| "sidebar-splits-toggle".into())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.split_rows.folded = !this.split_rows.folded;
                                    this.split_rows.revealed = None;
                                    cx.notify();
                                })),
                        ),
                )
                .when(!folded, |d| {
                    d.child(
                        div()
                            .id("sidebar-splits-scroll")
                            .debug_selector(|| "sidebar-splits-rows".into())
                            .track_scroll(&self.split_rows.scroll)
                            .max_h(px(room))
                            .overflow_y_scroll()
                            .px_2()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .children(rows),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_split_row(&self, split: &Split, cx: &mut Context<Self>) -> AnyElement {
        let p = self.palette();
        let id = split.id;
        let open = self.open_split().is_some_and(|open| open.id == id);
        let naming = self.split_rows.naming.as_ref().filter(|n| n.id == id);
        let heading = match (naming, &split.name) {
            (Some(naming), _) => Some(
                div()
                    .debug_selector(|| "split-name-input".into())
                    .on_action(cx.listener(|this, _: &NormalMode, window, cx| {
                        this.split_rows.naming = None;
                        window.focus(&this.focus);
                        cx.notify();
                    }))
                    // Its own menu, not the row's.
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .px_1()
                    .child(Input::new(&naming.input).appearance(false)),
            ),
            (None, Some(name)) => Some(
                div()
                    .debug_selector(move || format!("split-name-{id}"))
                    .px_2()
                    .pt_1()
                    .truncate()
                    .text_size(px(scale::META))
                    .font_weight(FontWeight::MEDIUM)
                    .child(name.clone()),
            ),
            (None, None) => None,
        };
        let segments = split.chats.iter().enumerate().map(|(ix, chat)| {
            let session = self.split_session(chat);
            let title = self.split_chat_title(chat);
            let in_use = open && ix == split.active;
            let tip = match session {
                Some(session) if self.view.shell.connected => {
                    format!("{title}\n{}", self.status_of(session, p).0)
                }
                _ => title.clone(),
            };
            let working = session.is_some_and(|session| self.shows_working(session));
            let color = self.split_chat_color(session, p);
            let chat = chat.clone();
            chrome::interactive_control(div().id(("split-segment", ix)), p, true)
                .debug_selector(move || format!("split-segment-{id}-{ix}"))
                .flex_1()
                .min_w_0()
                .h(px(control::HEIGHT))
                .px_2()
                .rounded(px(p.control_radius))
                .flex()
                .items_center()
                .gap_2()
                .text_size(px(scale::META))
                .text_color(rgb(if in_use { p.text } else { p.muted }))
                .when(in_use, |d| d.font_weight(FontWeight::SEMIBOLD))
                .hover(move |d| d.text_color(rgb(p.text)))
                .child(if working {
                    brand_spinner(10., p).into_any_element()
                } else {
                    status_dot(color).into_any_element()
                })
                .child(div().min_w_0().truncate().child(title))
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_split_on(id, Some(&chat), window, cx)
                }))
        });
        let mut parts = Vec::new();
        for (ix, segment) in segments.enumerate() {
            if ix > 0 {
                parts.push(
                    div()
                        .flex_shrink_0()
                        .w(gpui::px(1.))
                        .my_2()
                        .bg(rgb(p.border))
                        .into_any_element(),
                );
            }
            parts.push(segment.into_any_element());
        }
        div()
            .id(("split-row", id as usize))
            .debug_selector(move || format!("split-row-{id}"))
            .flex_shrink_0()
            .rounded(px(p.control_radius))
            .border_1()
            .border_color(rgb(p.border))
            .when(open, |d| d.bg(rgb(p.selected)))
            .children(heading)
            .child(div().flex().children(parts))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.open_split_menu(id, event.position, cx);
                }),
            )
            .into_any_element()
    }

    /// The rail's marks, one for each split.
    pub(in crate::ui) fn render_split_rail(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = self.palette();
        let open = self.open_split().map(|open| open.id);
        let mut splits = self.listed_splits(cx);
        // The open one always has its mark.
        if let Some(at) = splits.iter().position(|split| Some(split.id) == open)
            && at >= RAIL_MOST
        {
            splits.swap(at, RAIL_MOST - 1);
        }
        let more = splits.len().saturating_sub(RAIL_MOST);
        splits.truncate(RAIL_MOST);
        let mark =
            |split: Split| {
                let id = split.id;
                let open = self.open_split().is_some_and(|open| open.id == id);
                let title = self.split_title(&split);
                // One mark for all of them: the chat that needs the user most.
                let colors: Vec<u32> = split
                    .chats
                    .iter()
                    .map(|chat| self.split_chat_color(self.split_session(chat), p))
                    .collect();
                let urgent = [p.error, p.warning, p.success, p.busy, p.accent];
                let ring = urgent.into_iter().find(|color| colors.contains(color));
                chrome::interactive_control(div().id(("split-rail", id as usize)), p, true)
                    .debug_selector(move || format!("split-rail-{id}"))
                    .flex_shrink_0()
                    .size(px(RAIL_MARK))
                    .rounded(px(p.control_radius))
                    .bg(rgb(if open { p.selected } else { p.base }))
                    .hover(move |d| d.bg(rgb(p.selected)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        Icon::new(IconName::PanelRight)
                            .size(px(icon_size::XL))
                            .text_color(rgb(match (ring, open) {
                                (Some(color), _) => color,
                                (None, true) => p.text,
                                (None, false) => p.muted,
                            })),
                    )
                    .tooltip(move |window, cx| Tooltip::new(title.clone()).build(window, cx))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.open_split_menu(id, event.position, cx);
                        }),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_split_on(id, None, window, cx)
                    }))
                    .into_any_element()
            };
        let mut marks: Vec<_> = splits.into_iter().map(mark).collect();
        if more > 0 {
            marks.push(
                chrome::interactive_control(div().id("split-rail-more"), p, true)
                    .debug_selector(|| "split-rail-more".into())
                    .flex_shrink_0()
                    .px_1()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .hover(move |d| d.text_color(rgb(p.text)))
                    .cursor_pointer()
                    .child(format!("+{more}"))
                    .tooltip(|window, cx| Tooltip::new("Show every split").build(window, cx))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.split_rows.folded = false;
                        this.open_peek(shell::portrait::Peek::Pinned, cx);
                    }))
                    .into_any_element(),
            );
        }
        marks
    }

    fn open_split_menu(&mut self, id: u64, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.nav_menu = None;
        self.session_menu = None;
        self.lookout.menu = None;
        self.split_rows.menu = Some((id, at));
        cx.notify();
    }

    pub(in crate::ui) fn close_split_menu(&mut self) -> bool {
        self.split_rows.menu.take().is_some()
    }

    pub(in crate::ui) fn split_menu_shown(&self) -> bool {
        self.split_rows
            .menu
            .is_some_and(|(id, _)| self.kept_splits().get(id).is_some())
    }

    pub(in crate::ui) fn render_split_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (id, position) = self.split_rows.menu?;
        let split = self.kept_splits().get(id)?;
        let p = self.palette();
        let row = |at, id: &'static str, icon, label: &'static str| {
            self.menu_stop(at, id, menu_row(id, id.to_owned(), icon, label, false, p))
        };
        let list = self
            .with_menu_keys(menu_surface("split-menu", p), cx)
            .max_w(px(MENU_MAX_WIDTH))
            .child(
                div()
                    .flex_shrink_0()
                    .px_2()
                    .py_1()
                    .truncate()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(self.split_title(split)),
            )
            .child(
                row(1, "split-menu-open", IconName::ArrowRight, "Open").on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.split_rows.menu = None;
                        this.open_split_on(id, None, window, cx);
                    },
                )),
            )
            .child(
                row(2, "split-menu-rename", IconName::Replace, "Rename…").on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.split_rows.menu = None;
                        this.name_split(id, window, cx);
                    },
                )),
            )
            .child(menu_divider(p))
            .child(
                row(4, "split-menu-separate", IconName::Close, "Separate chats").on_click(
                    cx.listener(move |this, _, window, cx| {
                        this.split_rows.menu = None;
                        this.separate_split(id, window, cx);
                    }),
                ),
            );
        let close = menu_closer(cx, |this| this.split_rows.menu = None);
        Some(menu_layer(
            "split-menu-backdrop",
            position,
            list,
            close,
            window,
        ))
    }

    /// Type the split's name in its row: Enter or a click elsewhere keeps
    /// it, Escape does not, and an empty one goes back to the chats' names.
    fn name_split(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(split) = self.kept_splits().get(id) else {
            return;
        };
        let (name, chats) = (
            split.name.clone().unwrap_or_default(),
            Split {
                name: None,
                ..split.clone()
            },
        );
        let chats = self.split_title(&chats);
        self.split_rows.folded = false;
        // The rail has no room for it.
        if self.sidebar_collapsed {
            self.open_peek(shell::portrait::Peek::Pinned, cx);
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(chats)
                .default_value(name)
        });
        let _events = cx.subscribe_in(
            &input,
            window,
            move |this: &mut Self, input, event: &InputEvent, window, cx| {
                let done = matches!(event, InputEvent::PressEnter { .. });
                if !done && !matches!(event, InputEvent::Blur) {
                    return;
                }
                // Escape took it away first.
                if this.split_rows.naming.take_if(|n| n.id == id).is_none() {
                    return;
                }
                let name = input.read(cx).value().trim().to_owned();
                let name: String = name.chars().take(NAME_MOST).collect();
                this.rename_split(id, (!name.is_empty()).then_some(name), cx);
                if done {
                    window.focus(&this.focus);
                }
            },
        );
        input.update(cx, |input, cx| input.focus(window, cx));
        self.split_rows.naming = Some(Naming { id, input, _events });
        cx.notify();
    }

    /// The keyboard is in the name of a split.
    pub(in crate::ui) fn naming_split(&self, window: &Window, cx: &App) -> bool {
        let naming = self.split_rows.naming.as_ref();
        naming.is_some_and(|n| n.input.read(cx).focus_handle(cx).is_focused(window))
    }
}
