//! The composer's `#` menu: typing `#` (then a number or words) lists the
//! session repository's pull requests and the tracker's tickets that match,
//! and picking one puts `#12` or `PROJ-7` in the draft in place of what was
//! typed. Chat links those references (see `path_detect`), so the agent's
//! replies that mention them open them too.
//!
//! Searches run on the hub (`pr.search`, `tickets.search`) a moment after
//! typing stops. Like the `/` menu, this one owns Up, Down, Enter, Tab and
//! Esc only while it is open (its `RefMenu` key context exists only then),
//! and an IME composition keeps them.
use super::*;
use gpui::Task;
use wks_native::{
    kernel::methods,
    requests::WorkspaceRequest,
    workspace::references::{self, Choice, ChoiceKind, Token},
};

/// How long typing must pause before the hub is asked.
const SEARCH_DELAY: std::time::Duration = std::time::Duration::from_millis(180);
const ROW_HEIGHT: f32 = 26.;

/// The menu's own state; results live in the `pr-search` and
/// `ticket-search` request slots.
#[derive(Default)]
pub(in crate::ui) struct RefsUi {
    /// The highlighted row, for the query it was moved on.
    highlight: Option<(String, usize)>,
    /// The draft Esc closed the menu on; it reopens once the draft changes.
    dismissed: Option<String>,
    /// The (folder, query) last searched, so a repeat is not sent again.
    searched: Option<(String, String)>,
    /// The search waiting for typing to pause.
    pending: Option<Task<()>>,
}

/// What the open menu shows.
pub(in crate::ui) struct RefMenu {
    pub token: Token,
    pub rows: Vec<Choice>,
    /// A search for this query is on its way.
    pub searching: bool,
}

impl Workspace {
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
                .and_then(|t| t.0.first())
                .is_some_and(|t| t.available && t.signed_in);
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
        if self.refs.dismissed.as_deref() == Some(draft.as_ref()) {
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
        let prs = workspace.pr_search.ready().filter(|_| {
            matches!(&workspace.pr_search.request,
                Some(WorkspaceRequest::PrSearch { query, cwd: was })
                    if *query == token.query && Some(was) == cwd.as_ref())
        });
        let found = workspace.ticket_search.ready().filter(|_| {
            tickets
                && matches!(&workspace.ticket_search.request,
                    Some(WorkspaceRequest::TicketSearch { query }) if *query == token.query)
        });
        let rows = references::choices(prs, found, &token.query);
        let searching = self.refs.pending.is_some()
            || (cwd.is_some() && workspace.pr_search.is_loading())
            || (tickets && workspace.ticket_search.is_loading());
        Some(RefMenu {
            token,
            rows,
            searching,
        })
    }

    /// The composer's text changed: search for the new token once typing
    /// pauses, and forget a highlight or dismissal that no longer applies.
    pub(in crate::ui) fn follow_ref_token(&mut self, cx: &mut Context<Self>) {
        let draft = self.composer.read(cx).value().to_string();
        if self.refs.dismissed.as_ref().is_some_and(|d| *d != draft) {
            self.refs.dismissed = None;
        }
        let Some(token) = self.ref_token(cx) else {
            self.refs.pending = None;
            return;
        };
        // The tracker's status decides whether tickets are searched; read
        // it once, the first time a `#` is typed.
        if self.view.workspace.ticket_providers.request.is_none()
            && self.view.may_call(methods::TICKETS_PROVIDERS)
        {
            self.request(WorkspaceRequest::TicketProviders, cx);
        }
        let (cwd, _) = self.ref_sources();
        let key = (cwd.unwrap_or_default(), token.query.clone());
        if self.refs.searched.as_ref() == Some(&key) {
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

    fn ref_highlight(&self, menu: &RefMenu) -> usize {
        match &self.refs.highlight {
            Some((query, ix)) if *query == menu.token.query => {
                (*ix).min(menu.rows.len().saturating_sub(1))
            }
            _ => 0,
        }
    }

    fn ref_composing(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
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
        self.refs.highlight = Some((menu.token.query, next));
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

    /// Tab or Enter: put the highlighted reference in the draft.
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

    /// Enter inserts like Tab, unless what is typed already is the
    /// highlighted reference (`#12`): then Enter keeps its ordinary job.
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
        let choice = menu.rows[self.ref_highlight(&menu)].clone();
        if choice.insert == format!("#{}", menu.token.query) {
            cx.propagate();
            return;
        }
        self.ref_insert(&menu.token, &choice, window, cx);
    }

    /// Esc: close the menu for this draft.
    pub(in crate::ui) fn ref_close(
        &mut self,
        _: &RefClose,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ref_menu(cx).is_none() {
            cx.propagate();
            return;
        }
        self.refs.dismissed = Some(self.composer.read(cx).value().to_string());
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
        self.refs.highlight = None;
        self.refs.pending = None;
        self.composer.read(cx).focus_handle(cx).focus(window);
        cx.notify();
    }

    /// The menu above the composer's input: a row per pull request or
    /// ticket, or why there is none yet.
    pub(in crate::ui) fn render_ref_menu(&mut self, menu: RefMenu, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let highlight = self.ref_highlight(&menu);
        let note = |text: String| {
            div()
                .h(px(ROW_HEIGHT))
                .px_2()
                .flex()
                .items_center()
                .text_size(px(scale::META))
                .text_color(rgb(p.muted))
                .child(text)
        };
        let token = menu.token.clone();
        let mut list = div()
            .id("ref-menu-list")
            .max_h(px(ROW_HEIGHT * 2. * references::MENU_ROWS as f32 / 2.))
            .overflow_y_scroll()
            .flex()
            .flex_col();
        if menu.rows.is_empty() {
            list = list.child(note(if menu.searching {
                "Searching pull requests and tickets…".into()
            } else if menu.token.query.is_empty() {
                "No pull requests or tickets to show.".into()
            } else {
                format!("Nothing matches #{}.", menu.token.query)
            }));
        }
        for (ix, choice) in menu.rows.into_iter().enumerate() {
            list = list.child(self.render_ref_row(ix, &token, choice, ix == highlight, cx));
        }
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
            .child(list)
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
        let icon = match choice.kind {
            ChoiceKind::PullRequest => crate::ui::workspace::pull_request::icon(),
            ChoiceKind::Ticket => crate::ui::workspace::tickets::icon(),
        };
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
            .on_click(
                cx.listener(move |this, _, window, cx| {
                    this.ref_insert(&token, &choice, window, cx)
                }),
            )
    }

    /// Show a ticket on the Tickets page (a chat link to it).
    pub(in crate::ui) fn show_ticket(
        &mut self,
        key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tickets.preview = None;
        self.tickets.selected = Some(key);
        self.open_feature(Screen::Tickets, window, cx);
    }

    /// A ticket's page on the tracker, when the tracker's site is known.
    pub(in crate::ui) fn ticket_url(&self, key: &str) -> Option<String> {
        let site = &self
            .view
            .workspace
            .ticket_providers
            .ready()?
            .0
            .first()?
            .site;
        (!site.is_empty()).then(|| format!("{}/browse/{key}", site.trim_end_matches('/')))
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
            references::remember_projects(
                trackers
                    .0
                    .iter()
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
