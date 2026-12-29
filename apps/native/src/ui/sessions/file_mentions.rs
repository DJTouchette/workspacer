//! The composer's `@` menu: typing `@` (then some of a name) lists files of
//! the session's folder, and picking one writes the mention its agent reads
//! (see [`file_mentions::mention`]) in place of what was typed.
//!
//! The hub finds and ranks them (`search.files`) a moment after typing
//! stops, on the machine the session runs on. The menu shares its keys with
//! the `#` menu (the `RefMenu` key context and its actions): only one of the
//! two is open at a time, and each lets the other's keys pass.
use super::*;
use gpui::Task;
use wks_native::{
    kernel::methods,
    requests::WorkspaceRequest,
    topology::federation::host_of,
    workspace::file_mentions::{self, MENU_ROWS, Token},
};

/// How long typing must pause before the hub is asked: short, as it answers
/// from memory.
const SEARCH_DELAY: std::time::Duration = std::time::Duration::from_millis(80);
/// How long Enter waits for the answer on its way before it does its ordinary
/// job, looking every so often.
const ENTER_WAIT: std::time::Duration = std::time::Duration::from_millis(400);
const ENTER_LOOK: std::time::Duration = std::time::Duration::from_millis(20);
const ROW_HEIGHT: f32 = 26.;

/// The folder files are found in: on this hub's machine, or a linked one.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Source {
    host: Option<String>,
    cwd: String,
}

/// The menu's own state; the answer lives in the `file-mentions` slot.
#[derive(Default)]
pub(in crate::ui) struct MentionsUi {
    /// The row picked with the arrows, for this (session, query).
    highlight: Option<(String, String, Row)>,
    /// The (session, draft) Esc closed the menu on; it reopens once the
    /// draft changes.
    dismissed: Option<(String, String)>,
    /// What was last asked, so a frame drawn before the answer's slot says
    /// so does not ask again.
    searched: Option<(Source, String)>,
    /// The search waiting for typing to pause.
    pending: Option<Task<()>>,
    /// An Enter waiting for the answer to the name just typed.
    enter: Option<Task<()>>,
    /// The list's scroll, from the top for each (session, query).
    scroll: gpui::ScrollHandle,
    scrolled_for: Option<(String, String)>,
    /// The list's height in the last frame, to scroll a row into view.
    list_height: gpui::Pixels,
}

/// One thing the menu offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Row {
    /// By its path from the session's folder.
    File(String),
}

impl Row {
    /// What a pick writes in a message to `provider`.
    fn inserts(&self, provider: &wks_native::kernel::Provider) -> String {
        match self {
            Self::File(path) => file_mentions::mention(provider, path),
        }
    }

    /// Whether Enter may put it in place of `query` without an arrow pick:
    /// `query` means it, and does not spell it out already.
    fn meant(&self, query: &str) -> bool {
        match self {
            Self::File(path) => path != query && file_mentions::meant(query, path),
        }
    }
}

/// What Enter does in the open menu.
enum EnterKey {
    Insert(Token, Row),
    /// Its ordinary job: send, or a new line.
    Ordinary,
    /// The answer that decides is on its way.
    Wait,
}

/// What the open menu shows.
pub(in crate::ui) struct MentionMenu {
    token: Token,
    pub rows: Vec<Row>,
    /// `rows` answer this very query. Until they do, the last ones stay on
    /// screen but cannot be picked.
    pub settled: bool,
    /// Nothing asked for this query, and nothing is waiting to (the cursor
    /// moved onto an `@…` already written).
    unsearched: bool,
    truncated: bool,
    failure: Option<String>,
    /// Why files cannot be looked for here.
    unavailable: Option<&'static str>,
}

impl Workspace {
    fn mention_session(&self) -> String {
        self.view
            .sessions
            .selected
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default()
    }

    /// Where the selected session's files are, or why they cannot be listed.
    fn mention_source(&self) -> Result<Source, &'static str> {
        let session = self.selected_session().ok_or("No session is open.")?;
        let host = host_of(session.id.as_str());
        match host {
            Some(host) if !self.host_reachable(host) => {
                return Err("This session's machine is not connected.");
            }
            None if !self.view.shell.connected => return Err("Not connected."),
            None if !self.view.may_call(methods::SEARCH_FILES) => {
                return Err("This connection cannot list files.");
            }
            _ => {}
        }
        if session.cwd.as_str().is_empty() {
            return Err("This session has no folder.");
        }
        Ok(Source {
            host: host.map(str::to_owned),
            cwd: session.cwd.to_string(),
        })
    }

    /// The `@…` token at the composer's cursor, while the conversation shows.
    fn mention_token(&self, cx: &App) -> Option<Token> {
        if self.screen != Screen::Conversation
            || self.new_session
            || self.view.sessions.selected.is_none()
        {
            return None;
        }
        let input = self.composer.read(cx);
        let draft = input.value();
        let dismissed = self
            .mentions
            .dismissed
            .as_ref()
            .is_some_and(|(session, was)| {
                *session == self.mention_session() && was == draft.as_ref()
            });
        if dismissed {
            return None;
        }
        file_mentions::token_at(draft.as_ref(), input.cursor())
    }

    /// The open menu, if any.
    pub(in crate::ui) fn mention_menu(&self, cx: &App) -> Option<MentionMenu> {
        let token = self.mention_token(cx)?;
        let source = match self.mention_source() {
            Ok(source) => source,
            Err(reason) => {
                return Some(MentionMenu {
                    token,
                    rows: Vec::new(),
                    settled: true,
                    unsearched: false,
                    truncated: false,
                    failure: None,
                    unavailable: Some(reason),
                });
            }
        };
        let slot = &self.view.workspace.file_mentions;
        let (mut same_folder, mut current) = (false, false);
        if let Some(WorkspaceRequest::FileSearch {
            host, cwd, query, ..
        }) = &slot.request
        {
            same_folder = *host == source.host && *cwd == source.cwd;
            current = same_folder && *query == token.query;
        }
        let failure = slot.failure().filter(|_| current).map(str::to_owned);
        let found = slot
            .value
            .as_deref()
            .filter(|_| same_folder && slot.failure().is_none());
        Some(MentionMenu {
            rows: found
                .map(|f| f.paths.iter().cloned().map(Row::File).collect())
                .unwrap_or_default(),
            truncated: found.is_some_and(|f| f.truncated),
            settled: current && !slot.is_loading(),
            unsearched: !current
                && self.mentions.pending.is_none()
                && self
                    .mentions
                    .searched
                    .as_ref()
                    .is_none_or(|(at, query)| *at != source || *query != token.query),
            failure,
            unavailable: None,
            token,
        })
    }

    /// The composer's text changed: ask for the new token once typing pauses
    /// and forget a dismissal that no longer applies.
    pub(in crate::ui) fn follow_mention(&mut self, cx: &mut Context<Self>) {
        let draft = self.composer.read(cx).value();
        if self
            .mentions
            .dismissed
            .as_ref()
            .is_some_and(|(session, was)| {
                *session != self.mention_session() || was != draft.as_ref()
            })
        {
            self.mentions.dismissed = None;
        }
        self.schedule_mention_search(cx);
    }

    fn schedule_mention_search(&mut self, cx: &mut Context<Self>) {
        if self.mention_token(cx).is_none() || self.mention_source().is_err() {
            self.mentions.pending = None;
            return;
        }
        self.mentions.pending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                this.mentions.pending = None;
                this.search_mention(cx);
            });
        }));
    }

    /// Ask the hub for the token at the cursor, unless it is asking already.
    /// An answer is not reused: the agent may have written files since.
    fn search_mention(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let (Some(token), Ok(source)) = (self.mention_token(cx), self.mention_source()) else {
            return;
        };
        let slot = &self.view.workspace.file_mentions;
        let asking = slot.is_loading()
            && matches!(&slot.request,
                Some(WorkspaceRequest::FileSearch { host, cwd, query, .. })
                    if *host == source.host && *cwd == source.cwd && *query == token.query);
        if asking {
            return;
        }
        self.mentions.searched = Some((source.clone(), token.query.clone()));
        // Not a button's request: it leaves the page's notice alone.
        self.command(
            Command::Request(
                WorkspaceRequest::FileSearch {
                    host: source.host,
                    cwd: source.cwd,
                    query: token.query,
                    palette: false,
                }
                .into(),
            ),
            cx,
        );
    }

    /// The row picked with the arrows for this session and query, if any.
    fn mention_picked(&self, menu: &MentionMenu) -> Option<usize> {
        let (session, query, picked) = self.mentions.highlight.as_ref()?;
        if *session != self.mention_session() || *query != menu.token.query {
            return None;
        }
        menu.rows.iter().position(|row| row == picked)
    }

    /// The open menu with rows to pick, unless an IME composes.
    fn mention_for_keys(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<MentionMenu> {
        let menu = self
            .mention_menu(cx)
            .filter(|m| m.settled && !m.rows.is_empty())?;
        (!self.ref_composing(window, cx)).then_some(menu)
    }

    fn mention_move(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.mention_for_keys(window, cx) else {
            cx.propagate();
            return;
        };
        let current = self.mention_picked(&menu).unwrap_or(0) as isize;
        let next = (current + step).rem_euclid(menu.rows.len() as isize) as usize;
        self.mentions.highlight = Some((
            self.mention_session(),
            menu.token.query.clone(),
            menu.rows[next].clone(),
        ));
        // Scroll just enough to show the row.
        let height = self.mentions.list_height;
        if height > gpui::Pixels::ZERO {
            let top = px(next as f32 * ROW_HEIGHT);
            let view = -self.mentions.scroll.offset().y;
            let view = view.min(top).max(top + px(ROW_HEIGHT) - height);
            self.mentions
                .scroll
                .set_offset(gpui::point(gpui::Pixels::ZERO, -view));
        }
        cx.notify();
    }

    pub(in crate::ui) fn mention_up(
        &mut self,
        _: &RefUp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mention_move(-1, window, cx);
    }

    pub(in crate::ui) fn mention_down(
        &mut self,
        _: &RefDown,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mention_move(1, window, cx);
    }

    /// Tab: put the highlighted row in the draft. While the menu is open
    /// with nothing to pick, Tab does nothing rather than leave the composer.
    pub(in crate::ui) fn mention_accept(
        &mut self,
        _: &RefAccept,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.mention_for_keys(window, cx) else {
            if self.mention_menu(cx).is_none() || self.ref_composing(window, cx) {
                cx.propagate();
            }
            return;
        };
        let row = menu.rows[self.mention_picked(&menu).unwrap_or(0)].clone();
        self.insert_mention(&menu.token, &row, window, cx);
    }

    /// What Enter does now: it inserts a row picked with the arrows, or the
    /// first one when what was typed is part of its path, so that `ask @dana`
    /// is sent as it is.
    fn mention_enter_key(&self, cx: &App) -> EnterKey {
        let Some(mut menu) = self.mention_menu(cx) else {
            return EnterKey::Ordinary;
        };
        let query = &menu.token.query;
        if !menu.settled {
            return if query.trim().is_empty() || query.ends_with('/') {
                EnterKey::Ordinary
            } else {
                EnterKey::Wait
            };
        }
        let picked = self.mention_picked(&menu);
        match menu.rows.get(picked.unwrap_or(0)) {
            Some(row) if picked.is_some() || row.meant(query) => {
                let row = menu.rows.swap_remove(picked.unwrap_or(0));
                EnterKey::Insert(menu.token, row)
            }
            _ => EnterKey::Ordinary,
        }
    }

    pub(in crate::ui) fn mention_enter(
        &mut self,
        _: &RefEnter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ref_composing(window, cx) {
            cx.propagate();
            return;
        }
        match self.mention_enter_key(cx) {
            EnterKey::Insert(token, row) => self.insert_mention(&token, &row, window, cx),
            EnterKey::Ordinary => {
                self.mentions.enter = None;
                cx.propagate();
            }
            EnterKey::Wait => self.hold_mention_enter(window, cx),
        }
    }

    /// Enter came before the answer: do what it decides, or Enter's ordinary
    /// job once that takes too long. Typing on, or another session, drops it:
    /// the message is no longer the one it was pressed for.
    fn hold_mention_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mentions.enter.is_some() {
            return;
        }
        // Not a moment lost to the pause in typing.
        if self.mentions.pending.take().is_some() {
            self.search_mention(cx);
        }
        let pressed = (self.mention_session(), self.composer.read(cx).value());
        self.mentions.enter = Some(cx.spawn_in(window, async move |this, cx| {
            let mut waited = std::time::Duration::ZERO;
            loop {
                cx.background_executor().timer(ENTER_LOOK).await;
                waited += ENTER_LOOK;
                let done = this.update_in(cx, |this, window, cx| {
                    let now = (this.mention_session(), this.composer.read(cx).value());
                    let done = now != pressed || {
                        match this.mention_enter_key(cx) {
                            EnterKey::Insert(token, row) => {
                                this.insert_mention(&token, &row, window, cx);
                                true
                            }
                            EnterKey::Wait if waited < ENTER_WAIT => false,
                            _ => {
                                this.plain_enter(window, cx);
                                true
                            }
                        }
                    };
                    if done {
                        this.mentions.enter = None;
                    }
                    done
                });
                if done.unwrap_or(true) {
                    return;
                }
            }
        }));
    }

    /// The composer's Enter without its key press.
    fn plain_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.enter_sends {
            self.send(&SendMessage, window, cx);
        } else {
            self.composer.update(cx, |input, cx| {
                gpui::EntityInputHandler::replace_text_in_range(input, None, "\n", window, cx)
            });
        }
    }

    /// Esc: close the menu for this draft (an IME composition keeps Esc).
    pub(in crate::ui) fn mention_close(
        &mut self,
        _: &RefClose,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mention_menu(cx).is_none() || self.ref_composing(window, cx) {
            cx.propagate();
            return;
        }
        self.mentions.dismissed = Some((
            self.mention_session(),
            self.composer.read(cx).value().to_string(),
        ));
        self.mentions.pending = None;
        cx.notify();
    }

    /// Replace the whole `@…` token, past the cursor too, with what the row
    /// writes and a space; the cursor goes after it.
    fn insert_mention(
        &mut self,
        token: &Token,
        row: &Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.selected_session() else {
            return;
        };
        let text = format!("{} ", row.inserts(&session.provider));
        self.composer.update(cx, |input, cx| {
            let draft = input.value().to_string();
            let cursor = input.cursor().min(draft.len());
            let end = file_mentions::token_end(&draft, token, cursor);
            let (Some(before), Some(typed)) =
                (draft.get(..token.start), draft.get(token.start..end))
            else {
                return;
            };
            let utf16 = |s: &str| s.encode_utf16().count();
            let start = utf16(before);
            let range = start..start + utf16(typed);
            gpui::EntityInputHandler::replace_text_in_range(input, Some(range), &text, window, cx);
        });
        self.mentions.highlight = None;
        self.mentions.pending = None;
        self.mentions.enter = None;
        self.composer.read(cx).focus_handle(cx).focus(window);
        cx.notify();
    }

    /// The menu above the composer's input: a row each, or why there is
    /// none. Its list takes the room the `/` and `#` menus would.
    pub(in crate::ui) fn render_mention_menu(
        &mut self,
        menu: MentionMenu,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if menu.unsearched {
            self.schedule_mention_search(cx);
        }
        let p = self.palette();
        let highlight = self.mention_picked(&menu).unwrap_or(0);
        let owner = Some((self.mention_session(), menu.token.query.clone()));
        if self.mentions.scrolled_for != owner {
            self.mentions.scroll.set_offset(gpui::Point::default());
            self.mentions.scrolled_for = owner;
        }
        let note = |text: String, selector: &'static str| {
            div()
                .debug_selector(move || selector.into())
                .flex_shrink_0()
                .h(px(ROW_HEIGHT))
                .px_2()
                .flex()
                .items_center()
                .min_w_0()
                .text_size(px(scale::META))
                .text_color(rgb(p.muted))
                .child(div().truncate().child(text))
        };
        let state = if let Some(reason) = menu.unavailable {
            Some(note(reason.into(), "mention-menu-unavailable"))
        } else if let Some(error) = &menu.failure {
            Some(note(
                format!("Couldn't list files: {error}"),
                "mention-menu-failure",
            ))
        } else if !menu.rows.is_empty() {
            None
        } else if !menu.settled {
            Some(note("Looking for files…".into(), "mention-menu-searching"))
        } else if menu.token.query.is_empty() {
            Some(note(
                "No files in this folder.".into(),
                "mention-menu-empty",
            ))
        } else {
            Some(note(
                format!("No file matches @{}.", menu.token.query),
                "mention-menu-empty",
            ))
        };
        let cut = (menu.truncated && menu.failure.is_none()).then(|| {
            note(
                "This folder is too large to list every file.".into(),
                "mention-menu-truncated",
            )
        });
        let lines = menu.rows.len() + usize::from(state.is_some());
        let frame = if cut.is_some() {
            px(ROW_HEIGHT)
        } else {
            gpui::Pixels::ZERO
        };
        let (room, least) = self.composer_menu_room(px(ROW_HEIGHT), window);
        let list_height = (room - frame)
            .min(px(MENU_ROWS as f32 * ROW_HEIGHT))
            .max(least)
            .min(px(lines as f32 * ROW_HEIGHT));
        self.mentions.list_height = list_height;
        let rows: Vec<_> = menu
            .rows
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                let selected = menu.settled && ix == highlight;
                self.render_mention_row(ix, &menu, row.clone(), selected, cx)
            })
            .collect();
        div()
            .debug_selector(|| "mention-menu".into())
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
                    .id("mention-menu-list")
                    .debug_selector(|| "mention-menu-list".into())
                    .track_scroll(&self.mentions.scroll)
                    .overflow_y_scroll()
                    .h(list_height)
                    .flex()
                    .flex_col()
                    .children(state)
                    .children(rows),
            )
            .children(cut)
    }

    fn render_mention_row(
        &self,
        ix: usize,
        menu: &MentionMenu,
        offer: Row,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let p = self.palette();
        let (selector, icon, name, detail) = match &offer {
            Row::File(path) => {
                let (folder, name) = file_mentions::split(path);
                (
                    format!("mention-item-{path}"),
                    IconName::File,
                    name.to_owned(),
                    folder.to_owned(),
                )
            }
        };
        let row = div()
            .id(("mention-item", ix))
            .debug_selector(move || selector.clone())
            .h(px(ROW_HEIGHT))
            .flex_shrink_0()
            .px_2()
            .rounded_md()
            .when(selected, |d| d.bg(rgb(p.selected)))
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .text_size(px(scale::META))
            .child(
                Icon::new(icon)
                    .size(px(icon_size::SM))
                    .text_color(rgb(p.muted))
                    .flex_shrink_0(),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(if selected { p.accent } else { p.text }))
                    .child(name),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(detail),
            );
        if !menu.settled {
            return row;
        }
        let token = menu.token.clone();
        row.cursor_pointer()
            .hover(|d| d.bg(rgb(p.selected)))
            .on_click(cx.listener(move |this, _, window, cx| {
                // Only while the token the row was drawn for is still the
                // one at the cursor.
                if this.mention_token(cx).as_ref() == Some(&token) {
                    this.insert_mention(&token, &offer, window, cx)
                }
            }))
    }
}
