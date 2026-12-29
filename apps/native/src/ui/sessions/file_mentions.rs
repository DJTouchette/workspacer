//! The composer's `@` menu: typing `@` (then some of a name) lists files of
//! the session's folder, and picking one writes the mention its agent reads
//! (see [`file_mentions::mention`]) in place of what was typed. Below them it
//! lists other sessions that agent could read (`session_mentions.rs`).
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
    workspace::{
        file_mentions::{self, MENU_ROWS, Token},
        references::Choice,
        session_mentions::{FILES_BESIDE, Offer},
    },
};

/// How long typing must pause before the hub is asked: short, as it answers
/// from memory.
const SEARCH_DELAY: std::time::Duration = std::time::Duration::from_millis(80);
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
    /// The composer's text at its last change.
    draft: String,
    /// Where the token being typed starts, and what stood behind it when it
    /// was begun: `@main` typed in front of a word is no part of that word.
    begun: Option<(usize, String)>,
    /// The list's scroll, from the top for each (session, query).
    scroll: gpui::ScrollHandle,
    scrolled_for: Option<(String, String)>,
    /// The same for the sessions below the files.
    session_scroll: gpui::ScrollHandle,
    /// The heights of the two lists in the last frame, to scroll a row into
    /// view.
    heights: [gpui::Pixels; 2],
}

/// One thing the menu offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Row {
    /// By its path from the session's folder.
    File(String),
    /// Another session.
    Session(Offer),
}

impl Row {
    /// What a pick writes in a message to `provider`.
    fn inserts(&self, provider: &wks_native::kernel::Provider) -> String {
        match self {
            Self::File(path) => file_mentions::mention(provider, path),
            Self::Session(offer) => offer.insert.clone(),
        }
    }

    /// The same thing, whatever a session is called or doing by now.
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Session(one), Self::Session(other)) => one.key == other.key,
            _ => self == other,
        }
    }

    /// Whether Enter may put it in place of `query` without an arrow pick:
    /// `query` means it, and does not spell it out already. A path typed in
    /// full may still need its quotes.
    fn meant(&self, query: &str, provider: &wks_native::kernel::Provider) -> bool {
        match self {
            Self::File(path) => {
                file_mentions::meant(query, path)
                    && (path != query || self.inserts(provider).ends_with('"'))
            }
            Self::Session(offer) => offer.meant(query),
        }
    }
}

/// What the open menu shows.
pub(in crate::ui) struct MentionMenu {
    token: Token,
    /// The files, then the sessions.
    pub rows: Vec<Row>,
    /// How many of `rows` are files.
    files: usize,
    /// The files answer this very query. Until they do, the last ones stay on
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

impl MentionMenu {
    fn sessions(&self) -> bool {
        self.rows.len() > self.files
    }

    /// Whether the list says something of the files instead of showing any:
    /// always when they could not be looked for, but not merely that none
    /// match while sessions do.
    fn notes_files(&self) -> bool {
        self.unavailable.is_some()
            || self.failure.is_some()
            || self.files == 0 && !(self.settled && self.sessions())
    }

    /// The lines of the files' list and of the sessions': beside each other,
    /// each has a heading.
    fn lines(&self) -> [usize; 2] {
        let files = self.files + usize::from(self.notes_files());
        match self.rows.len() - self.files {
            0 => [files, 0],
            sessions => [files + usize::from(files > 0), sessions + 1],
        }
    }

    /// The list row `ix` is in, and its line there.
    fn place(&self, ix: usize) -> (usize, usize) {
        match ix.checked_sub(self.files) {
            Some(ix) => (1, 1 + ix),
            None => (0, ix + usize::from(self.sessions())),
        }
    }

    fn pickable(&self, ix: usize) -> bool {
        self.settled || ix >= self.files
    }

    /// The row marked while none is picked with the arrows: the first, or the
    /// first session that is meant when that file is not. A file typed in full
    /// is what was meant, whatever a session is called. None before the files
    /// are there.
    fn first(&self, provider: &wks_native::kernel::Provider) -> Option<usize> {
        let meant = |row: &Row| row.meant(&self.token.query, provider);
        let first = self.rows.first().filter(|_| self.settled)?;
        if matches!(first, Row::File(path) if *path == self.token.query) {
            return Some(0);
        }
        let session = || (self.files..self.rows.len()).find(|ix| meant(&self.rows[*ix]));
        Some(if meant(first) {
            0
        } else {
            session().unwrap_or(0)
        })
    }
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
        let mut menu = self.file_menu(self.mention_token(cx)?);
        let sessions = self.session_offers(&menu.token.query);
        menu.files = menu.rows.len();
        menu.rows.extend(sessions.into_iter().map(Row::Session));
        Some(menu)
    }

    /// The menu with files alone.
    fn file_menu(&self, token: Token) -> MentionMenu {
        let source = match self.mention_source() {
            Ok(source) => source,
            Err(reason) => {
                return MentionMenu {
                    token,
                    rows: Vec::new(),
                    files: 0,
                    settled: true,
                    unsearched: false,
                    truncated: false,
                    failure: None,
                    unavailable: Some(reason),
                };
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
        MentionMenu {
            rows: found
                .map(|f| f.paths.iter().cloned().map(Row::File).collect())
                .unwrap_or_default(),
            files: 0,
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
        }
    }

    /// The composer's text changed: ask for the new token once typing pauses
    /// and forget a dismissal that no longer applies.
    pub(in crate::ui) fn follow_mention(&mut self, cx: &mut Context<Self>) {
        let input = self.composer.read(cx);
        let (draft, cursor) = (input.value(), input.cursor());
        match file_mentions::token_at(&draft, cursor) {
            Some(token) if self.mentions.draft.get(..=token.start) != draft.get(..=token.start) => {
                self.mentions.begun = Some((token.start, draft[cursor..].to_owned()));
            }
            // Kept without a token too: undo or a backspace can bring it back.
            _ => {}
        }
        self.mentions.draft = draft.to_string();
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
        let at = menu.rows.iter().position(|row| row.same(picked));
        at.filter(|ix| menu.pickable(*ix))
    }

    /// The marked row: picked with the arrows, else [`MentionMenu::first`].
    fn mention_marked(&self, menu: &MentionMenu) -> Option<usize> {
        let provider = &self.selected_session()?.provider;
        self.mention_picked(menu).or_else(|| menu.first(provider))
    }

    /// The open menu with rows to pick, unless an IME composes or the draft
    /// is on its way.
    fn mention_for_keys(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<MentionMenu> {
        let menu = self
            .mention_menu(cx)
            .filter(|m| (m.settled || m.sessions()) && !m.rows.is_empty())
            .filter(|_| !self.composer_held())?;
        (!self.ref_composing(window, cx)).then_some(menu)
    }

    fn mention_move(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.mention_for_keys(window, cx) else {
            cx.propagate();
            return;
        };
        // Files that answer something else are passed over.
        let from = if menu.settled { 0 } else { menu.files };
        let count = (menu.rows.len() - from) as isize;
        let next = match self.mention_marked(&menu) {
            Some(marked) => (marked as isize - from as isize + step).rem_euclid(count),
            None => step.min(0).rem_euclid(count),
        };
        let next = from + next as usize;
        self.mentions.highlight = Some((
            self.mention_session(),
            menu.token.query.clone(),
            menu.rows[next].clone(),
        ));
        // Scroll just enough to show the row.
        let (list, line) = menu.place(next);
        let height = self.mentions.heights[list];
        if height > gpui::Pixels::ZERO {
            let scroll = match list {
                0 => &self.mentions.scroll,
                _ => &self.mentions.session_scroll,
            };
            let top = px(line as f32 * ROW_HEIGHT);
            let view = -scroll.offset().y;
            let view = view.min(top).max(top + px(ROW_HEIGHT) - height);
            scroll.set_offset(gpui::point(gpui::Pixels::ZERO, -view));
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
        let menu = self.mention_for_keys(window, cx);
        let Some((menu, marked)) = menu.and_then(|menu| {
            let marked = self.mention_marked(&menu)?;
            Some((menu, marked))
        }) else {
            if self.mention_menu(cx).is_none() || self.ref_composing(window, cx) {
                cx.propagate();
            }
            return;
        };
        let row = menu.rows[marked].clone();
        self.insert_mention(&menu.token, &row, window, cx);
    }

    /// The row Enter puts in the draft: one picked with the arrows, or the
    /// marked one when what was typed is part of its path or title, so that
    /// `ask @dana` is sent as it is. None before the rows answer the very
    /// text typed: Enter never waits.
    fn mention_enter_row(&self, menu: &MentionMenu) -> Option<Row> {
        let provider = &self.selected_session()?.provider;
        let picked = self.mention_picked(menu);
        let row = &menu.rows[self.mention_marked(menu)?];
        (picked.is_some() || row.meant(&menu.token.query, provider)).then(|| row.clone())
    }

    pub(in crate::ui) fn mention_enter(
        &mut self,
        _: &RefEnter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let menu = self.mention_for_keys(window, cx);
        match menu.and_then(|menu| Some((self.mention_enter_row(&menu)?, menu.token))) {
            Some((row, token)) => self.insert_mention(&token, &row, window, cx),
            None => cx.propagate(),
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
    /// writes and a space; the cursor goes after it. A draft on its way is
    /// left as it was sent.
    fn insert_mention(
        &mut self,
        token: &Token,
        row: &Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.selected_session().filter(|_| !self.composer_held()) else {
            return;
        };
        let mut text = row.inserts(&session.provider);
        let input = self.composer.read(cx);
        let draft = input.value().to_string();
        let cursor = input.cursor().min(draft.len());
        let begun = self.mentions.begun.as_ref();
        let after = begun.filter(|(start, _)| *start == token.start);
        let mut end = file_mentions::token_end(&draft, token, cursor, after.map(|(_, a)| &**a));
        let (Some(before), Some(rest)) = (draft.get(..token.start), draft.get(end..)) else {
            return;
        };
        // One space after it, the one already there if any; none before the
        // punctuation that follows.
        let closed = rest.starts_with([',', ';', ':', '!', '?', ')', ']', '.', '"', '\'', '`']);
        if !closed {
            text.push(' ');
            end += usize::from(rest.starts_with(' '));
        }
        let utf16 = |s: &str| s.encode_utf16().count();
        let start = utf16(before);
        let range = start..start + utf16(&draft[token.start..end]);
        // Where this change begins, for a draft that was sent.
        self.extras.composer_from = start;
        self.composer.update(cx, |input, cx| {
            gpui::EntityInputHandler::replace_text_in_range(input, Some(range), &text, window, cx);
        });
        // The cursor still stands at the name: it is done.
        if closed {
            self.mentions.dismissed = Some((
                self.mention_session(),
                self.composer.read(cx).value().to_string(),
            ));
        }
        if let Row::Session(offer) = row {
            self.add_draft_ref(Choice::session(offer));
        }
        self.mentions.highlight = None;
        self.mentions.pending = None;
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
        let highlight = self.mention_marked(&menu);
        let owner = Some((self.mention_session(), menu.token.query.clone()));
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
        } else if !menu.notes_files() {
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
        // Files scroll above the sessions, so both groups are in view. Half a
        // row says there are more.
        let [files, sessions] = menu.lines().map(|lines| lines as f32);
        let most = match menu.sessions() {
            true if files > FILES_BESIDE as f32 + 1. => FILES_BESIDE as f32 + 1.5,
            true => files,
            false => files.min(MENU_ROWS as f32),
        };
        let frame = if cut.is_some() {
            px(ROW_HEIGHT)
        } else {
            gpui::Pixels::ZERO
        };
        let (room, least) = self.composer_menu_room(px(ROW_HEIGHT), window);
        let list_height = (room - frame)
            .min(px((most + sessions) * ROW_HEIGHT))
            .max(least)
            .min(px((files + sessions) * ROW_HEIGHT));
        // Where it is tight, each gets its half.
        let sessions = px(sessions * ROW_HEIGHT)
            .min((list_height / 2.).max(list_height - px(most * ROW_HEIGHT)));
        self.mentions.heights = [list_height - sessions, sessions];
        if self.mentions.scrolled_for != owner {
            // Where both would show little but their headings, start past them.
            let tight = menu.sessions() && list_height < px(4. * ROW_HEIGHT);
            let start = gpui::point(
                gpui::Pixels::ZERO,
                if tight {
                    px(-ROW_HEIGHT)
                } else {
                    gpui::Pixels::ZERO
                },
            );
            self.mentions.scroll.set_offset(start);
            self.mentions.session_scroll.set_offset(start);
            self.mentions.scrolled_for = owner;
        }
        let mut rows: Vec<_> = menu
            .rows
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                self.render_mention_row(ix, &menu, row.clone(), highlight == Some(ix), cx)
            })
            .collect();
        let session_rows = rows.split_off(menu.files);
        let heading = |text: &'static str, shown: bool| {
            shown.then(|| {
                note(text.into(), "mention-menu-heading")
                    .text_size(px(scale::CAPTION))
                    .font_weight(FontWeight::SEMIBOLD)
            })
        };
        let headed = !session_rows.is_empty();
        let file_heading = headed && (state.is_some() || !rows.is_empty());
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
                    .h(self.mentions.heights[0])
                    .flex()
                    .flex_col()
                    .children(heading("Files", file_heading))
                    .children(state)
                    .children(rows),
            )
            .child(
                div()
                    .id("mention-menu-sessions")
                    .debug_selector(|| "mention-menu-sessions".into())
                    .track_scroll(&self.mentions.session_scroll)
                    .overflow_y_scroll()
                    .h(self.mentions.heights[1])
                    .flex()
                    .flex_col()
                    .children(heading("Sessions", headed))
                    .children(session_rows),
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
        let icon = |icon: IconName| {
            Icon::new(icon)
                .size(px(icon_size::SM))
                .text_color(rgb(p.muted))
                .flex_shrink_0()
                .into_any_element()
        };
        let (selector, icon, name, detail) = match &offer {
            Row::File(path) => {
                let (folder, name) = file_mentions::split(path);
                (
                    format!("mention-item-{path}"),
                    icon(IconName::File),
                    name.to_owned(),
                    folder.to_owned(),
                )
            }
            Row::Session(offer) => (
                format!("mention-session-{}", offer.key),
                chrome::provider_glyph(&offer.provider, icon_size::SM, p),
                offer.title.clone(),
                self.session_offer_detail(offer),
            ),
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
            .child(icon)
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
        if !menu.pickable(ix) {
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
