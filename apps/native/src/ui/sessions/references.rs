//! The composer's `#` menu: typing `#` (then a number or words) lists the
//! session repository's pull requests and the tracker's tickets that match,
//! and picking one puts `#12` or `PROJ-7` in the draft in place of what was
//! typed. Chat links those references (see `path_detect`), so the agent's
//! replies that mention them open them too.
//!
//! Searches run on the hub (`pr.search`, `tickets.search`) a moment after
//! typing stops. Like the `/` menu, this one owns Up, Down, Enter, Tab and
//! Esc only while it is open (its `RefMenu` key context exists only then),
//! and an IME composition keeps them. Enter on a number (`#12`) keeps its
//! ordinary job unless a row was picked with the arrows: `#12` is already a
//! reference, and Enter must not swap it for `#1203`.
use super::*;
use gpui::Task;
use wks_native::{
    kernel::methods,
    requests::WorkspaceRequest,
    workspace::{
        references::{self, Choice, ChoiceKind, Token},
        tickets::Tracker,
    },
};

/// How long typing must pause before the hub is asked.
const SEARCH_DELAY: std::time::Duration = std::time::Duration::from_millis(180);
const ROW_HEIGHT: f32 = 26.;

/// The menu's own state; results live in the `pr-search` and
/// `ticket-search` request slots. What it remembers belongs to one session
/// and draft, so switching sessions never carries it over.
#[derive(Default)]
pub(in crate::ui) struct RefsUi {
    /// The row picked with the arrows: (session, query, row id).
    highlight: Option<(String, String, String)>,
    /// The (session, draft) Esc closed the menu on; it reopens once the
    /// draft changes.
    dismissed: Option<(String, String)>,
    /// The (folder, query) last searched, so a repeat is not sent again.
    searched: Option<(String, String)>,
    /// The search waiting for typing to pause.
    pending: Option<Task<()>>,
    /// The list's scroll, from the top for each (session, query).
    pub scroll: gpui::ScrollHandle,
    pub scrolled_for: Option<(String, String)>,
    /// The list's height in the last frame, to scroll a row into view.
    pub list_height: gpui::Pixels,
    /// References picked into each session's draft (shown as icon chips above
    /// the composer while their token stays in the draft).
    pub picked: HashMap<String, Vec<Choice>>,
}

/// What the open menu shows.
pub(in crate::ui) struct RefMenu {
    pub token: Token,
    pub rows: Vec<Choice>,
    /// A search for this query is waiting or on its way.
    pub searching: bool,
    /// Why a search for this query failed.
    pub failure: Option<String>,
    /// Nothing searched this query yet, and nothing is on its way (the
    /// cursor moved onto a `#…` already written).
    pub unsearched: bool,
}

fn choice_icon(choice: &Choice) -> Icon {
    match choice.kind {
        ChoiceKind::PullRequest => crate::ui::workspace::pull_request::icon(),
        ChoiceKind::Ticket => crate::ui::workspace::tickets::icon(),
        ChoiceKind::Session { .. } => super::session_mentions::icon(),
    }
}

impl Workspace {
    fn ref_session(&self) -> String {
        self.view
            .sessions
            .selected
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default()
    }

    /// Where `#` searches can look: the selected session's folder (pull
    /// requests) and whether the tracker is signed in (tickets).
    fn ref_sources(&self) -> (Option<String>, bool) {
        let cwd = self
            .selected_session()
            .map(|s| s.cwd.to_string())
            .filter(|cwd| !cwd.is_empty() && self.view.may_call(methods::PR_SEARCH));
        let tickets = self.view.may_call(methods::TICKETS_SEARCH)
            && self
                .view
                .workspace
                .ticket_providers
                .ready()
                .is_some_and(|t| t.ready().is_some());
        (cwd, tickets)
    }

    /// The `#…` token at the composer's cursor, while the conversation shows.
    fn ref_token(&self, cx: &App) -> Option<Token> {
        if self.screen != Screen::Conversation || self.new_session {
            return None;
        }
        self.selected_session()?;
        let input = self.composer.read(cx);
        let draft = input.value();
        if self
            .refs
            .dismissed
            .as_ref()
            .is_some_and(|(session, d)| *session == self.ref_session() && d == draft.as_ref())
        {
            return None;
        }
        references::token_at(draft.as_ref(), input.cursor())
    }

    /// The open menu, if any: the rows found for the token being typed.
    pub(in crate::ui) fn ref_menu(&self, cx: &App) -> Option<RefMenu> {
        let token = self.ref_token(cx)?;
        let (cwd, tickets) = self.ref_sources();
        if cwd.is_none() && !tickets {
            return None;
        }
        let workspace = &self.view.workspace;
        // Only an answer for this very (folder, query) counts.
        let pr_current = cwd.as_ref().is_some_and(|cwd| {
            matches!(&workspace.pr_search.request,
                Some(WorkspaceRequest::PrSearch { query, cwd: was })
                    if *query == token.query && was == cwd)
        });
        let tickets_current = tickets
            && matches!(&workspace.ticket_search.request,
                Some(WorkspaceRequest::TicketSearch { query }) if *query == token.query);
        let prs = workspace.pr_search.ready().filter(|_| pr_current);
        let found = workspace.ticket_search.ready().filter(|_| tickets_current);
        let rows = references::choices(prs, found, &token.query);
        let pending = self.refs.pending.is_some();
        let pr_loading = pr_current && workspace.pr_search.is_loading();
        let tickets_loading = tickets_current && workspace.ticket_search.is_loading();
        let unsearched = !pending
            && ((cwd.is_some() && !pr_current) || (tickets && !tickets_current))
            && !pr_loading
            && !tickets_loading;
        let failure = [
            pr_current.then(|| workspace.pr_search.failure()).flatten(),
            tickets_current
                .then(|| workspace.ticket_search.failure())
                .flatten(),
        ]
        .into_iter()
        .flatten()
        .next()
        .map(str::to_owned);
        Some(RefMenu {
            searching: pending || pr_loading || tickets_loading || unsearched,
            token,
            rows,
            failure,
            unsearched,
        })
    }

    /// The composer's text changed: search for the new token once typing
    /// pauses (a search that failed for it is tried again), and forget a
    /// dismissal that no longer applies.
    pub(in crate::ui) fn follow_ref_token(&mut self, cx: &mut Context<Self>) {
        self.schedule_ref_search(true, cx);
    }

    /// Search for the token at the cursor once typing pauses, unless it was
    /// searched already (and, with `retry`, did not fail).
    fn schedule_ref_search(&mut self, retry: bool, cx: &mut Context<Self>) {
        let draft = self.composer.read(cx).value().to_string();
        if self
            .refs
            .dismissed
            .as_ref()
            .is_some_and(|(session, d)| *session != self.ref_session() || *d != draft)
        {
            self.refs.dismissed = None;
        }
        let Some(token) = self.ref_token(cx) else {
            self.refs.pending = None;
            return;
        };
        // The tracker's status decides whether tickets are searched. The
        // controller reads it on connecting; read it here if that has not
        // answered.
        if self.view.workspace.ticket_providers.request.is_none()
            && self.view.may_call(methods::TICKETS_PROVIDERS)
        {
            self.request(WorkspaceRequest::TicketProviders, cx);
        }
        let (cwd, _) = self.ref_sources();
        let key = (cwd.unwrap_or_default(), token.query.clone());
        // A failed search is tried again when the token is typed again.
        let workspace = &self.view.workspace;
        let failed = retry
            && (matches!(&workspace.pr_search.request,
                    Some(WorkspaceRequest::PrSearch { cwd, query }) if *cwd == key.0 && *query == key.1)
                && workspace.pr_search.failure().is_some()
                || matches!(&workspace.ticket_search.request,
                    Some(WorkspaceRequest::TicketSearch { query }) if *query == key.1)
                    && workspace.ticket_search.failure().is_some());
        if self.refs.searched.as_ref() == Some(&key) && !failed {
            return;
        }
        self.refs.pending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                this.refs.pending = None;
                this.search_refs(cx);
            });
        }));
    }

    /// Ask the hub for what the token at the cursor names.
    fn search_refs(&mut self, cx: &mut Context<Self>) {
        let Some(token) = self.ref_token(cx) else {
            return;
        };
        let (cwd, tickets) = self.ref_sources();
        self.refs.searched = Some((cwd.clone().unwrap_or_default(), token.query.clone()));
        if let Some(cwd) = cwd {
            self.request(
                WorkspaceRequest::PrSearch {
                    cwd,
                    query: token.query.clone(),
                },
                cx,
            );
        }
        if tickets {
            self.request(WorkspaceRequest::TicketSearch { query: token.query }, cx);
        }
        cx.notify();
    }

    /// The row picked with the arrows for this session and query, if any.
    fn ref_picked(&self, menu: &RefMenu) -> Option<usize> {
        let (session, query, id) = self.refs.highlight.as_ref()?;
        if *session != self.ref_session() || *query != menu.token.query {
            return None;
        }
        menu.rows.iter().position(|row| row.id() == *id)
    }

    fn ref_highlight(&self, menu: &RefMenu) -> usize {
        self.ref_picked(menu).unwrap_or(0)
    }

    pub(in crate::ui) fn ref_composing(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.composer
            .update(cx, |input, cx| {
                gpui::EntityInputHandler::marked_text_range(input, window, cx)
            })
            .is_some_and(|range| !range.is_empty())
    }

    /// The open menu with rows to pick, unless an IME composes.
    fn ref_menu_for_keys(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<RefMenu> {
        let menu = self.ref_menu(cx).filter(|m| !m.rows.is_empty())?;
        (!self.ref_composing(window, cx)).then_some(menu)
    }

    fn ref_move(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.ref_menu_for_keys(window, cx) else {
            cx.propagate();
            return;
        };
        let current = self.ref_highlight(&menu) as isize;
        let next = (current + step).rem_euclid(menu.rows.len() as isize) as usize;
        self.refs.highlight = Some((
            self.ref_session(),
            menu.token.query.clone(),
            menu.rows[next].id(),
        ));
        // Scroll just enough to show the row.
        let height = self.refs.list_height;
        if height > gpui::Pixels::ZERO {
            let top = px(next as f32 * ROW_HEIGHT);
            let bottom = top + px(ROW_HEIGHT);
            let view = -self.refs.scroll.offset().y;
            let view = if top < view {
                top
            } else if bottom > view + height {
                bottom - height
            } else {
                view
            };
            self.refs
                .scroll
                .set_offset(gpui::point(gpui::Pixels::ZERO, -view));
        }
        cx.notify();
    }

    pub(in crate::ui) fn ref_up(&mut self, _: &RefUp, window: &mut Window, cx: &mut Context<Self>) {
        self.ref_move(-1, window, cx);
    }

    pub(in crate::ui) fn ref_down(
        &mut self,
        _: &RefDown,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ref_move(1, window, cx);
    }

    /// Tab: put the highlighted reference in the draft.
    pub(in crate::ui) fn ref_accept(
        &mut self,
        _: &RefAccept,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.ref_menu_for_keys(window, cx) else {
            cx.propagate();
            return;
        };
        let ix = self.ref_highlight(&menu);
        let choice = menu.rows[ix].clone();
        self.ref_insert(&menu.token, &choice, window, cx);
    }

    /// Enter inserts like Tab, except that it keeps its ordinary job (send,
    /// or a new line) when what is typed already is the highlighted
    /// reference, or is a number (or a bare `#`) no row was picked for
    /// with the arrows: `#12` then Enter sends `#12`, never `#1203`.
    pub(in crate::ui) fn ref_enter(
        &mut self,
        _: &RefEnter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.ref_menu_for_keys(window, cx) else {
            cx.propagate();
            return;
        };
        let picked = self.ref_picked(&menu);
        let choice = menu.rows[picked.unwrap_or(0)].clone();
        let query = &menu.token.query;
        let typed = choice.insert == format!("#{query}");
        let number = query.is_empty() || references::is_number(query);
        if typed || (number && picked.is_none()) {
            cx.propagate();
            return;
        }
        self.ref_insert(&menu.token, &choice, window, cx);
    }

    /// Esc: close the menu for this draft (an IME composition keeps Esc).
    pub(in crate::ui) fn ref_close(
        &mut self,
        _: &RefClose,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ref_menu(cx).is_none() || self.ref_composing(window, cx) {
            cx.propagate();
            return;
        }
        self.refs.dismissed = Some((
            self.ref_session(),
            self.composer.read(cx).value().to_string(),
        ));
        self.refs.pending = None;
        cx.notify();
    }

    /// Replace the `#…` token with the reference and a space, leaving the
    /// cursor after it and the rest of the draft as it was.
    pub(in crate::ui) fn ref_insert(
        &mut self,
        token: &Token,
        choice: &Choice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = format!("{} ", choice.insert);
        self.composer.update(cx, |input, cx| {
            let draft = input.value().to_string();
            let cursor = input.cursor().min(draft.len());
            if token.start > cursor || !draft.is_char_boundary(token.start) {
                return;
            }
            let utf16 = |s: &str| s.encode_utf16().count();
            let range = utf16(&draft[..token.start])..utf16(&draft[..cursor]);
            gpui::EntityInputHandler::replace_text_in_range(input, Some(range), &text, window, cx);
        });
        if choice.kind == ChoiceKind::Ticket {
            references::remember_keys([choice.insert.as_str()]);
        }
        self.add_draft_ref(choice.clone());
        self.refs.highlight = None;
        self.refs.pending = None;
        self.composer.read(cx).focus_handle(cx).focus(window);
        cx.notify();
    }

    /// Record a reference chip for the selected session (deduplicated by id).
    pub(in crate::ui) fn add_draft_ref(&mut self, choice: Choice) {
        let session = self.ref_session();
        if session.is_empty() {
            return;
        }
        let list = self.refs.picked.entry(session).or_default();
        let id = choice.id();
        if let Some(existing) = list.iter_mut().find(|c| c.id() == id) {
            *existing = choice;
        } else {
            list.push(choice);
        }
    }

    /// Picked references for the selected session whose token is still in the
    /// draft (so deleting `#12` or `PROJ-7` from text clears its chip too).
    pub(in crate::ui) fn draft_refs(&self, cx: &App) -> Vec<Choice> {
        self.refs_in(&self.ref_session(), &self.composer.read(cx).value())
    }

    /// References picked for `session` that `draft` still names.
    pub(in crate::ui) fn refs_in(&self, session: &str, draft: &str) -> Vec<Choice> {
        let picked = self.refs.picked.get(session).into_iter().flatten();
        picked
            .filter(|c| references::draft_contains_ref(draft, &c.insert))
            .cloned()
            .collect()
    }

    /// Remove a reference chip and strip its token from the draft.
    pub(in crate::ui) fn remove_draft_ref(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.ref_session();
        let removed = self.refs.picked.get_mut(&session).and_then(|list| {
            let pos = list.iter().position(|c| c.id() == id)?;
            Some(list.remove(pos))
        });
        if let Some(choice) = removed {
            let current = self.composer.read(cx).value().to_string();
            let next = references::remove_ref_from_draft(&current, &choice.insert);
            if next != current {
                self.composer
                    .update(cx, |input, cx| input.set_value(next, window, cx));
            }
            self.composer.read(cx).focus_handle(cx).focus(window);
            cx.notify();
        }
    }

    /// Icon chips above the composer for what was picked into the draft.
    pub(in crate::ui) fn render_draft_refs(
        &self,
        refs: Vec<Choice>,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let busy = self.composer_held();
        div()
            .debug_selector(|| "composer-refs".into())
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .children(refs.into_iter().enumerate().map(|(ix, choice)| {
                let id = choice.id();
                let chip_selector = format!("draft-ref-{id}");
                let remove_selector = format!("draft-ref-remove-{id}");
                let icon = choice_icon(&choice);
                let tip_text = if choice.title.is_empty() {
                    choice.label.clone()
                } else {
                    format!("{} · {}", choice.label, choice.title)
                };
                let open_choice = choice.clone();
                let remove_id = id.clone();
                div()
                    .id(("draft-ref", ix))
                    .debug_selector(move || chip_selector.clone())
                    .pl_2()
                    .pr_1()
                    .py_1()
                    .rounded_md()
                    .bg(rgb(p.selected))
                    .max_w_full()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .id(("draft-ref-open", ix))
                            .cursor_pointer()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_1()
                            .tooltip(move |window, cx| {
                                gpui_component::tooltip::Tooltip::new(tip_text.clone())
                                    .build(window, cx)
                            })
                            .on_click(cx.listener(
                                move |this, _, window, cx| match &open_choice.kind {
                                    ChoiceKind::Session { key, .. } => {
                                        this.command(Command::Select(key.as_str().into()), cx);
                                    }
                                    ChoiceKind::Ticket => {
                                        this.show_ticket(open_choice.label.clone(), window, cx);
                                    }
                                    ChoiceKind::PullRequest => {
                                        if open_choice.url.starts_with("https://")
                                            || open_choice.url.starts_with("http://")
                                        {
                                            cx.open_url(&open_choice.url);
                                        }
                                    }
                                },
                            ))
                            .child(
                                icon.size(px(icon_size::SM))
                                    .text_color(rgb(p.accent))
                                    .flex_shrink_0(),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(mono_font())
                                    .text_size(px(scale::CAPTION))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(p.text))
                                    .child(choice.label.clone()),
                            )
                            .when(!choice.title.is_empty(), |d| {
                                d.child(
                                    div()
                                        .max_w(px(220.))
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(scale::CAPTION))
                                        .text_color(rgb(p.muted))
                                        .child(choice.title.clone()),
                                )
                            }),
                    )
                    .child(
                        self.icon_button(
                            SharedString::from(format!("remove-draft-ref-{ix}")),
                            "Remove reference",
                            IconName::Close,
                            !busy,
                        )
                        .debug_selector(move || remove_selector.clone())
                        .size(px(20.))
                        .when(!busy, |d| {
                            d.on_click(cx.listener(move |this, _, window, cx| {
                                this.remove_draft_ref(&remove_id, window, cx)
                            }))
                        }),
                    )
            }))
    }

    /// The menu above the composer's input: a row per pull request or
    /// ticket, or why there is none yet. Its list takes the room the `/`
    /// menu would (up to [`references::MENU_ROWS`] rows), yielding to the
    /// dock's cards the same way.
    pub(in crate::ui) fn render_ref_menu(
        &mut self,
        menu: RefMenu,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if menu.unsearched {
            // The cursor moved onto a `#…` nothing searched yet.
            self.schedule_ref_search(false, cx);
        }
        let p = self.palette();
        let highlight = self.ref_highlight(&menu);
        let owner = Some((self.ref_session(), menu.token.query.clone()));
        if self.refs.scrolled_for != owner {
            self.refs.scroll.set_offset(gpui::Point::default());
            self.refs.scrolled_for = owner;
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
        let failure = menu
            .failure
            .as_ref()
            .map(|e| note(format!("Couldn't search: {e}"), "ref-menu-failure"));
        let empty = (menu.rows.is_empty() && failure.is_none()).then(|| {
            if menu.searching {
                note(
                    "Searching pull requests and tickets…".into(),
                    "ref-menu-searching",
                )
            } else if menu.token.query.is_empty() {
                note(
                    "No pull requests or tickets to show.".into(),
                    "ref-menu-empty",
                )
            } else {
                note(
                    format!("Nothing matches #{}.", menu.token.query),
                    "ref-menu-empty",
                )
            }
        });
        let lines = menu.rows.len() + usize::from(failure.is_some()) + usize::from(empty.is_some());
        let (room, least) = self.composer_menu_room(px(ROW_HEIGHT), window);
        let cap = px(references::MENU_ROWS as f32 * ROW_HEIGHT);
        let total = px(lines as f32 * ROW_HEIGHT);
        let list_height = room.min(cap).max(least).min(total);
        self.refs.list_height = list_height;
        let token = menu.token.clone();
        let rows: Vec<_> = menu
            .rows
            .into_iter()
            .enumerate()
            .map(|(ix, choice)| self.render_ref_row(ix, &token, choice, ix == highlight, cx))
            .collect();
        div()
            .debug_selector(|| "ref-menu".into())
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
                    .id("ref-menu-list")
                    .debug_selector(|| "ref-menu-list".into())
                    .track_scroll(&self.refs.scroll)
                    .overflow_y_scroll()
                    .h(list_height)
                    .flex()
                    .flex_col()
                    .children(empty)
                    .children(rows)
                    .children(failure),
            )
    }

    fn render_ref_row(
        &self,
        ix: usize,
        token: &Token,
        choice: Choice,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let p = self.palette();
        let id = choice.id();
        let selector = format!("ref-item-{id}");
        let icon = choice_icon(&choice);
        let token = token.clone();
        div()
            .id(SharedString::from(format!("ref-item-{ix}")))
            .debug_selector(move || selector.clone())
            .h(px(ROW_HEIGHT))
            .flex_shrink_0()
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
            .child(
                icon.size(px(icon_size::SM))
                    .text_color(rgb(p.muted))
                    .flex_shrink_0(),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .font_family(mono_font())
                    .text_color(rgb(if selected { p.accent } else { p.text }))
                    .child(choice.label.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(if choice.finished { p.muted } else { p.text }))
                    .child(choice.title.clone()),
            )
            .when(!choice.status.is_empty(), |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child(choice.status.clone()),
                )
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                // Only while the token the row was drawn for is still the
                // one at the cursor.
                if this.ref_token(cx).as_ref() == Some(&token) {
                    this.ref_insert(&token, &choice, window, cx)
                }
            }))
    }

    /// Show a ticket on the Tickets page (a chat link to it).
    pub(in crate::ui) fn show_ticket(
        &mut self,
        key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let asked = key.clone();
        if self.ask_window(window, cx, move |this, window, cx| {
            this.show_ticket(asked, window, cx)
        }) {
            return;
        }
        self.tickets.preview = None;
        self.tickets.selected = Some(key);
        self.open_feature(Screen::Tickets, window, cx);
    }

    /// A ticket's page on the tracker, when the tracker's site is known.
    pub(in crate::ui) fn ticket_url(&self, key: &str) -> Option<String> {
        self.view.workspace.ticket_providers.ready()?.url(key)
    }

    /// Keep the ticket projects chat links in step with what the tracker
    /// named: its configured projects and the keys of tickets it listed.
    /// Chat already drawn is parsed again with new projects on the next
    /// frame (its views' ids carry `references::epoch`).
    pub(in crate::ui) fn sync_ticket_projects(&self, next: &View) {
        let was = &self.view.workspace;
        let now = &next.workspace;
        if now.ticket_providers.number != was.ticket_providers.number
            && let Some(trackers) = now.ticket_providers.ready()
        {
            // The tracker's answer replaces what earlier answers taught.
            let signed_in = |t: &&Tracker| t.available && t.signed_in;
            references::replace_projects(
                trackers.0.iter().any(|t| signed_in(&t)),
                trackers
                    .0
                    .iter()
                    .filter(signed_in)
                    .flat_map(|t| t.projects.iter().map(String::as_str)),
            );
        }
        for (slot, before) in [
            (&now.tickets_mine, was.tickets_mine.number),
            (&now.ticket_search, was.ticket_search.number),
        ] {
            if slot.number != before
                && let Some(list) = slot.ready()
            {
                references::remember_keys(list.tickets.iter().map(|t| t.key.as_str()));
            }
        }
        if now.ticket.number != was.ticket.number
            && let Some(ticket) = now.ticket.ready()
        {
            references::remember_keys([ticket.summary.key.as_str()]);
        }
    }
}

#[cfg(test)]
impl Workspace {
    /// The (session, draft) Esc closed the `#` menu on.
    pub(in crate::ui) fn refs_dismissed(&self) -> Option<(String, String)> {
        self.refs.dismissed.clone()
    }
}
