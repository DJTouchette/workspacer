//! The Tickets page: the issue tracker's open tickets assigned to the user,
//! and one ticket's details (description, comments, attachments) with
//! previews of image and text attachments. Everything is read on the hub,
//! as the user signed in to the tracker there; a saved attachment goes to
//! this computer's downloads folder. Changes to tickets are in
//! `ticket_writes`.
use super::*;
use crate::ui::shell::features;
use gpui::AnyElement;
use gpui_component::tooltip::Tooltip;
use wks_native::{
    kernel::methods,
    requests::WorkspaceRequest,
    workspace::tickets::{self, Attachment, Category, Content, Summary, Ticket, Tracker},
};

pub(in crate::ui) const DESCRIPTION: &str = "Open tickets assigned to you. Pick one to read it, preview its attachments, start a session on it or hand it to the agent.";

pub(in crate::ui) const ICON: &str = "lucide/ticket.svg";
const ATTACHMENT_ICON: &str = "lucide/paperclip.svg";
/// The list's key column: fits PROJECT-12345 in the mono face.
const KEY_WIDTH: f32 = 96.;
/// Lines of a text attachment the preview draws.
const PREVIEW_LINES: usize = 4000;

/// How to set Jira up, shown while the hub cannot reach it.
const SETUP: &str = "Save your site, email and token file in Settings, or sign in to Atlassian's CLI on the hub's machine (`acli jira auth login`); attachments then open in the browser. For GitHub, GitLab or Gitea issues, use that form there.";

pub(in crate::ui) fn icon() -> Icon {
    Icon::empty().path(ICON)
}

/// The page's own state; the data lives in the view's request slots.
#[derive(Default)]
pub(in crate::ui) struct TicketsUi {
    /// The ticket whose details show; `None` shows the list.
    pub selected: Option<String>,
    /// The attachment open under its row.
    pub preview: Option<String>,
    /// Tickets opened before this one (from a parent, sub-task or link),
    /// for Back.
    pub back: Vec<String>,
    /// "Start work" filled in the New session form with this ticket.
    pub start: Option<crate::ui::launch::ticket::TicketStart>,
    /// Changes being written and made.
    pub writes: super::ticket_writes::TicketWrites,
    /// Deciding about changes agents ask for.
    pub proposals: super::ticket_proposals::ProposalsUi,
    /// The previewed image, decoded once: (attachment id, image).
    image: std::cell::RefCell<Option<(String, Arc<gpui::Image>)>>,
}

pub(in crate::ui) fn category_color(category: Category, p: Palette) -> u32 {
    match category {
        Category::Done => p.success,
        Category::InProgress => p.accent,
        Category::Todo => p.muted,
    }
}

impl Workspace {
    /// Load what the page shows: the tracker's status and the list, and the
    /// selected ticket again.
    pub(in crate::ui) fn open_tickets(&mut self, cx: &mut Context<Self>) {
        self.request(WorkspaceRequest::TicketProviders, cx);
        self.request(WorkspaceRequest::TicketsMine, cx);
        if let Some(key) = self.tickets.selected.clone() {
            self.request(WorkspaceRequest::Ticket { key }, cx);
        }
    }

    /// Show one ticket's details (from the list, a link or a parent).
    pub(in crate::ui) fn open_ticket(&mut self, key: String, cx: &mut Context<Self>) {
        if let Some(was) = self.tickets.selected.replace(key.clone())
            && was != key
        {
            self.tickets.back.push(was);
        }
        self.tickets.preview = None;
        self.tickets.selected = Some(key.clone());
        self.request(WorkspaceRequest::Ticket { key }, cx);
        cx.notify();
    }

    /// The tracker to show: one that works, else the first that does not. The
    /// last answer stays while a refresh runs.
    pub(super) fn tracker(&self) -> Option<&Tracker> {
        let all = self.view.workspace.ticket_providers.value.as_ref()?;
        all.ready().or(all.0.first())
    }

    /// What the tracker a ticket or project is on is called.
    pub(super) fn tracker_name(&self, key: &str) -> &'static str {
        let all = self.view.workspace.ticket_providers.value.as_ref();
        let on = all.and_then(|all| all.of(key));
        tickets::tracker_label(on.map_or("", |tracker| &tracker.id))
    }

    fn preview_attachment(&mut self, id: String, cx: &mut Context<Self>) {
        if self.tickets.preview.as_deref() == Some(&id) {
            self.tickets.preview = None;
        } else {
            self.tickets.preview = Some(id.clone());
            let loaded = matches!(
                &self.view.workspace.ticket_attachment.request,
                Some(WorkspaceRequest::TicketAttachment { id: was }) if *was == id
            ) && self.view.workspace.ticket_attachment.ready().is_some();
            if !loaded {
                self.request(WorkspaceRequest::TicketAttachment { id }, cx);
            }
        }
        cx.notify();
    }

    /// "Send to agent": the ticket, quoted, in the composer for the user to
    /// edit and send.
    fn send_ticket_to_agent(
        &mut self,
        ticket: &Ticket,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = ticket_brief(ticket);
        self.screen = Screen::Conversation;
        self.prefill(&text, window, cx);
        self.add_draft_ref(wks_native::workspace::references::Choice::ticket(
            &ticket.summary,
        ));
    }

    pub(in crate::ui) fn tickets_refresh(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let connected = self.view.shell.connected;
        let refresh = self
            .quiet_button("tickets-refresh", "Refresh", IconName::Redo, connected)
            .debug_selector(|| "tickets-refresh".into())
            .when(connected, |d| {
                d.on_click(cx.listener(|this, _, _, cx| this.open_tickets(cx)))
            });
        Some(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(refresh)
                .children(self.render_new_ticket_button(cx))
                .into_any_element(),
        )
    }

    pub(in crate::ui) fn render_tickets(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let page = div().flex().flex_col().gap_4();
        // A request the controller cannot send (disconnected, or a tier
        // without tickets.*) would leave "Checking…" up for ever.
        if !self.view.may_call(methods::TICKETS_PROVIDERS) {
            return page.child(
                chrome::notice_line(
                    "This connection's access does not include tickets.",
                    chrome::Tone::Info,
                    p,
                )
                .debug_selector(|| "tickets-unavailable".into()),
            );
        }
        // Whatever the tracker's state: they wait for the user all the same.
        let list = self.tickets.selected.is_none() && !self.ticket_form_open();
        let page = page.children(list.then(|| self.render_proposals(cx)).flatten());
        let providers = &self.view.workspace.ticket_providers;
        if !self.view.shell.connected && self.tracker().is_none() {
            return page.child(chrome::notice_line(
                "Connect to the hub to see your tickets.",
                chrome::Tone::Info,
                p,
            ));
        }
        match self.tracker().cloned() {
            None if providers.is_loading() || providers.request.is_none() => {
                return page.child(chrome::notice_line(
                    "Checking the issue tracker…",
                    chrome::Tone::Loading,
                    p,
                ));
            }
            None => {
                let error = providers
                    .failure()
                    .unwrap_or("The hub has no issue tracker; it may need an update.")
                    .to_owned();
                return page.child(chrome::notice_line(error, chrome::Tone::Error, p));
            }
            Some(tracker) if !(tracker.available && tracker.signed_in) => {
                return page.child(self.render_ticket_setup(&tracker, cx));
            }
            Some(_) => {}
        }
        if self.ticket_form_open() {
            return page.child(self.render_ticket_create(cx));
        }
        match self.tickets.selected.clone() {
            Some(key) => page.child(self.render_ticket(key.as_str(), window, cx)),
            None => page.child(self.render_ticket_list(cx)),
        }
    }

    /// The tracker is not set up or not signed in: why, and how to fix it.
    fn render_ticket_setup(&self, tracker: &Tracker, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let mut card = chrome::card(p)
            .debug_selector(|| "tickets-setup".into())
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(chrome::scale::HEADING))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!(
                                "Connect {}",
                                if tracker.label.is_empty() {
                                    "Jira"
                                } else {
                                    &tracker.label
                                }
                            )),
                    )
                    .child(
                        self.primary_button("tickets-open-settings", "Configure in Settings", true)
                            .debug_selector(|| "tickets-open-settings".into())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.enter_settings_section(
                                    crate::ui::shell::settings::SettingsSection::Integrations,
                                    cx,
                                );
                                this.show_screen(Screen::Settings, window, cx);
                            })),
                    ),
            );
        if !tracker.error.is_empty() {
            card = card.child(chrome::notice_line(
                tracker.error.clone(),
                chrome::Tone::Warning,
                p,
            ));
        }
        for problem in &tracker.problems {
            card = card.child(chrome::notice_line(
                problem.clone(),
                chrome::Tone::Warning,
                p,
            ));
        }
        let setup = match tracker.id.as_str() {
            "gitlab" | "gitea" => {
                "Check its site, token file and projects in Settings. They are saved on the hub's machine."
            }
            "github" => {
                "Sign in on the hub's machine with `gh auth login`, as for pull requests, and check the repositories in Settings."
            }
            _ => SETUP,
        };
        card.child(
            div()
                .text_size(px(chrome::scale::META))
                .text_color(rgb(p.muted))
                .child(setup),
        )
    }

    fn render_ticket_list(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let slot = &self.view.workspace.tickets_mine;
        let mut list = div().flex().flex_col().gap_1();
        let trackers = self.view.workspace.ticket_providers.value.as_ref();
        for tracker in trackers
            .iter()
            .flat_map(|all| &all.0)
            .filter(|t| t.available && t.signed_in)
            .filter(|t| !t.user.is_empty() || !t.site.is_empty())
        {
            let via = if tracker.transport == "acli" {
                " · via acli"
            } else {
                ""
            };
            let who = [tracker.user.as_str(), tracker.site.as_str()]
                .into_iter()
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            list = list.child(
                div()
                    .pb_2()
                    .text_size(px(chrome::scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(format!("{who}{via}")),
            );
        }
        // The last list stays while a refresh runs.
        let Some(tickets) = slot.value.clone() else {
            return list.child(match slot.failure() {
                Some(error) => chrome::notice_line(error.to_owned(), chrome::Tone::Error, p),
                None if slot.request.is_none() && !self.view.shell.connected => {
                    chrome::notice_line(
                        "Connect to the hub to see your tickets.",
                        chrome::Tone::Info,
                        p,
                    )
                }
                None => chrome::notice_line("Loading your tickets…", chrome::Tone::Loading, p),
            });
        };
        if slot.is_loading() {
            list = list.child(chrome::notice_line("Refreshing…", chrome::Tone::Loading, p));
        }
        if !tickets.problem.is_empty() {
            list = list.child(
                chrome::notice_line(tickets.problem.clone(), chrome::Tone::Warning, p)
                    .debug_selector(|| "tickets-problem".into()),
            );
        }
        if tickets.tickets.is_empty() {
            return list.child(features::empty_note(
                "No open tickets are assigned to you.",
                p,
            ));
        }
        for (ix, ticket) in tickets.tickets.iter().enumerate() {
            list = list.child(self.render_ticket_row(ix, ticket, cx));
        }
        if tickets.truncated {
            list = list.child(
                div()
                    .pt_2()
                    .text_size(px(chrome::scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child("Showing the most recently updated; there are more."),
            );
        }
        list
    }

    fn render_ticket_row(
        &self,
        ix: usize,
        ticket: &Summary,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette();
        let key = ticket.key.clone();
        let selector = format!("ticket-row-{}", ticket.key);
        chrome::interactive_control(div().id(("ticket-row", ix)), p, true)
            .debug_selector(move || selector.clone())
            .px_3()
            .py_2()
            .rounded(px(p.control_radius))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(p.selected)))
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(KEY_WIDTH))
                    .font_family(mono_font())
                    .text_size(px(chrome::scale::META))
                    .text_color(rgb(p.muted))
                    .child(ticket.key.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().truncate().text_size(px(chrome::scale::LABEL)).child(
                        if ticket.title.is_empty() {
                            ticket.key.clone()
                        } else {
                            ticket.title.clone()
                        },
                    ))
                    .when(!ticket.kind().is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(px(chrome::scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child(ticket.kind()),
                        )
                    }),
            )
            .children(self.ticket_session_mark(ix, &ticket.key, cx))
            .child(status_pill(ticket, p))
            .on_click(cx.listener(move |this, _, _, cx| this.open_ticket(key.clone(), cx)))
    }

    /// A ticket some session already works on, and the way to it: starting
    /// it twice is easy to do and hard to notice.
    fn ticket_session_mark(
        &self,
        ix: usize,
        key: &str,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        use wks_native::sessions::session_references::Kind;
        let mut on_it = self.view.sessions.roster.iter().filter(|session| {
            session
                .references
                .iter()
                .any(|r| r.kind == Kind::Ticket && r.key.eq_ignore_ascii_case(key))
        });
        let first = on_it.next()?;
        let id = first.id.to_string();
        let title = self.session_title(first);
        let label = match on_it.count() {
            0 => "In a session",
            _ => "In sessions",
        };
        let selector = format!("ticket-session-{key}");
        Some(
            self.quiet_button(format!("ticket-session-{ix}"), label, IconName::Bot, true)
                .debug_selector(move || selector.clone())
                .flex_shrink_0()
                .py_1()
                .tooltip(move |window, cx| {
                    Tooltip::new(format!("Open “{title}”")).build(window, cx)
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.open_alerted_session(id.clone(), window, cx)
                })),
        )
    }

    fn render_ticket(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let previous = self.tickets.back.last().cloned();
        let back = self
            .quiet_button(
                "ticket-back",
                if previous.is_some() {
                    "Back"
                } else {
                    "All tickets"
                },
                IconName::ArrowLeft,
                true,
            )
            .debug_selector(|| "ticket-back".into())
            .on_click(cx.listener(|this, _, _, cx| {
                this.tickets.preview = None;
                match this.tickets.back.pop() {
                    Some(key) => {
                        this.tickets.selected = Some(key.clone());
                        this.request(WorkspaceRequest::Ticket { key }, cx);
                    }
                    None => this.tickets.selected = None,
                }
                cx.notify();
            }));
        let all = previous.is_some().then(|| {
            self.quiet_button("ticket-all", "All tickets", IconName::Menu, true)
                .debug_selector(|| "ticket-all".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.tickets.back.clear();
                    this.tickets.selected = None;
                    this.tickets.preview = None;
                    cx.notify();
                }))
        });
        let page = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(div().flex().gap_1().child(back).children(all));
        let slot = &self.view.workspace.ticket;
        let mine = matches!(&slot.request, Some(WorkspaceRequest::Ticket { key: k }) if k == key);
        // Shared, not copied: a ticket can carry a long description and
        // hundreds of comments. A refresh keeps it on screen.
        let ticket = mine.then(|| slot.value.clone()).flatten();
        let Some(ticket) = ticket else {
            let Some(error) = slot.failure().filter(|_| mine) else {
                let loading = format!("Loading {key}…");
                return page.child(chrome::notice_line(loading, chrome::Tone::Loading, p));
            };
            // On GitHub `owner/repo#12` may be a pull request, which its page
            // leads to.
            let trackers = self.view.workspace.ticket_providers.value.as_ref();
            let tracker = trackers.and_then(|all| all.of(key));
            let label = tracker.map_or("Jira", |tracker| tickets::tracker_label(&tracker.id));
            let open = self.ticket_url(key).map(|url| {
                self.button("ticket-open-unread", tickets::open_label(label), true)
                    .debug_selector(|| "ticket-open-unread".into())
                    .on_click(move |_, _, cx| cx.open_url(&url))
            });
            return page
                .child(chrome::notice_line(
                    error.to_owned(),
                    chrome::Tone::Error,
                    p,
                ))
                .child(div().flex().children(open));
        };
        let mut page = page
            .child(self.render_ticket_header(&ticket, cx))
            .children(self.render_ticket_move(&ticket, cx));
        if !ticket.description.is_empty() {
            page = page.child(
                section("Description", p).child(self.render_untrusted_markdown(
                    &format!("ticket-{}-description", ticket.summary.key),
                    &ticket.description,
                    window,
                    cx,
                )),
            );
        }
        if ticket.parent.is_some() || !ticket.subtasks.is_empty() {
            page = page.child(self.render_ticket_relations(&ticket, cx));
        }
        if !ticket.attachments.is_empty() {
            page = page.child(self.render_ticket_attachments(&ticket, cx));
        }
        page.child(self.render_ticket_comments(&ticket, window, cx))
    }

    fn render_ticket_header(&self, ticket: &Arc<Ticket>, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let summary = &ticket.summary;
        let open = web_url(&summary.url);
        let agent = ticket.clone();
        let work = ticket.clone();
        let can_start = self.can_start_ticket();
        let can_send = self.selected_session().is_some();
        let people = [
            (!summary.assignee.is_empty()).then(|| format!("Assigned to {}", summary.assignee)),
            (!ticket.reporter.is_empty()).then(|| format!("Reported by {}", ticket.reporter)),
            (!ticket.created.is_empty())
                .then(|| format!("Created {}", tickets::day(&ticket.created))),
            (!summary.updated.is_empty())
                .then(|| format!("Updated {}", tickets::day(&summary.updated))),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        chrome::card(p)
            .debug_selector(|| "ticket-header".into())
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(chrome::scale::META))
                    .text_color(rgb(p.muted))
                    .child(
                        [summary.key.as_str(), summary.kind().as_str()]
                            .into_iter()
                            .filter(|t| !t.is_empty())
                            .collect::<Vec<_>>()
                            .join(" · "),
                    )
                    .child(div().flex_1())
                    .children(self.ticket_session_mark(usize::MAX, &summary.key, cx))
                    .child(self.render_ticket_status(ticket, status_pill(summary, p), cx)),
            )
            .child(
                div()
                    .text_size(px(chrome::scale::HEADING))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(if summary.title.is_empty() {
                        summary.key.clone()
                    } else {
                        summary.title.clone()
                    }),
            )
            .when(!people.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(px(chrome::scale::META))
                        .text_color(rgb(p.muted))
                        .child(people),
                )
            })
            .when(!ticket.labels.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .children(ticket.labels.iter().map(|label| {
                            div()
                                .px_2()
                                .rounded_full()
                                .bg(rgb(p.selected))
                                .text_size(px(chrome::scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child(label.clone())
                        })),
                )
            })
            .children(self.render_attached_ticket(&summary.key, cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .when_some(open, |d, open| {
                        d.child(
                            self.quiet_button(
                                "ticket-open",
                                tickets::open_label(summary.tracker()),
                                IconName::ExternalLink,
                                true,
                            )
                            .on_click(move |_, _, cx| cx.open_url(&open)),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        self.button("ticket-send", "Send to agent", can_send)
                            .debug_selector(|| "ticket-send".into())
                            .when(can_send, |d| {
                                d.on_click(cx.listener(move |this, _, window, cx| {
                                    this.send_ticket_to_agent(&agent, window, cx)
                                }))
                            }),
                    )
                    .child(
                        self.primary_button("ticket-start", "Start work", can_start)
                            .debug_selector(|| "ticket-start".into())
                            .when(can_start, |d| {
                                d.on_click(cx.listener(move |this, _, window, cx| {
                                    this.start_ticket(&work, window, cx)
                                }))
                            }),
                    ),
            )
    }

    /// For a ticket attached to the selected session: whether its agent
    /// hears what others change on it, and the button that changes it.
    fn render_attached_ticket(&self, key: &str, cx: &mut Context<Self>) -> Option<Div> {
        let p = self.palette();
        let session = self.selected_session()?;
        let controls = self.render_reference_updates(
            session.id.as_str(),
            self.attached_ticket(key)?,
            "ticket-updates".into(),
            cx,
        )?;
        let failed = self
            .view
            .status("reference-notify")
            .and_then(|s| s.error.map(str::to_owned));
        Some(
            div()
                .debug_selector(|| "ticket-attached".into())
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .text_size(px(chrome::scale::META))
                        .text_color(rgb(p.muted))
                        .child(format!("Attached to “{}” ·", session.title()))
                        .child(controls),
                )
                .children(failed.map(|e| chrome::notice_line(e, chrome::Tone::Error, p))),
        )
    }

    fn render_ticket_relations(&self, ticket: &Ticket, cx: &mut Context<Self>) -> Div {
        let mut rows = section("Related", self.palette());
        if let Some(parent) = &ticket.parent {
            rows = rows.child(self.render_related(0, "Parent", parent, cx));
        }
        for (ix, sub) in ticket.subtasks.iter().enumerate() {
            rows = rows.child(self.render_related(ix + 1, "Sub-task", sub, cx));
        }
        rows
    }

    fn render_related(
        &self,
        ix: usize,
        label: &'static str,
        ticket: &Summary,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette();
        let key = ticket.key.clone();
        chrome::interactive_control(div().id(("ticket-related", ix)), p, true)
            .px_2()
            .py_1()
            .rounded(px(p.control_radius))
            .hover(|s| s.bg(rgb(p.selected)))
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(chrome::scale::BODY))
            .child(div().flex_shrink_0().text_color(rgb(p.muted)).child(label))
            .child(
                div()
                    .flex_shrink_0()
                    .font_family(mono_font())
                    .text_color(rgb(p.accent))
                    .child(ticket.key.clone()),
            )
            .child(div().min_w_0().truncate().child(ticket.title.clone()))
            .child(div().flex_1())
            .child(status_pill(ticket, p))
            .on_click(cx.listener(move |this, _, _, cx| this.open_ticket(key.clone(), cx)))
    }

    fn render_ticket_attachments(&self, ticket: &Ticket, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let mut rows = section("Attachments", p);
        let saved = &self.view.workspace.ticket_attachment_save;
        // The last save's result, under the attachment it was for.
        let saved_id = match &saved.request {
            Some(WorkspaceRequest::SaveTicketAttachment { id }) => Some(id.as_str()),
            _ => None,
        };
        for (ix, attachment) in ticket.attachments.iter().enumerate() {
            rows = rows.child(self.render_attachment(ix, attachment, cx));
            if saved_id == Some(attachment.id.as_str()) {
                if let Some(path) = saved.ready().map(|s| s.path.clone()) {
                    rows = rows.child(chrome::notice_line(
                        format!("Saved to {path}"),
                        chrome::Tone::Success,
                        p,
                    ));
                } else if let Some(error) = saved.failure() {
                    rows = rows.child(chrome::notice_line(
                        error.to_owned(),
                        chrome::Tone::Error,
                        p,
                    ));
                }
            }
            if self.tickets.preview.as_deref() == Some(&attachment.id) {
                rows = rows.child(self.render_attachment_preview(attachment));
            }
        }
        if !ticket.attachments.iter().any(|a| a.downloadable) {
            rows = rows.child(
                div()
                    .text_size(px(chrome::scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child("Previews need an API token on the hub; these open in the browser."),
            );
        }
        rows
    }

    fn render_attachment(&self, ix: usize, attachment: &Attachment, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let connected = self.view.shell.connected;
        // Larger files would not fit in one bus message; they open in the
        // browser only.
        let fits = attachment.size <= tickets::MAX_DOWNLOAD;
        let downloadable = attachment.downloadable && fits;
        let previewable = downloadable && (attachment.image() || attachment.text());
        let (preview_id, save_id) = (attachment.id.clone(), attachment.id.clone());
        let url = web_url(&attachment.url);
        let detail = [
            (attachment.size > 0).then(|| tickets::size_label(attachment.size)),
            (!attachment.author.is_empty()).then(|| attachment.author.clone()),
            (!attachment.created.is_empty()).then(|| tickets::day(&attachment.created).to_owned()),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        let detail = if attachment.downloadable && !fits {
            format!("{detail} · too large to preview here")
        } else {
            detail
        };
        let open = self.tickets.preview.as_deref() == Some(&attachment.id);
        div()
            .flex()
            .items_center()
            .gap_2()
            .py_1()
            .child(
                Icon::empty()
                    .path(ATTACHMENT_ICON)
                    .size(px(icon_size::MD))
                    .text_color(rgb(p.muted)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(chrome::scale::BODY))
                            .child(attachment.name.clone()),
                    )
                    .when(!detail.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(px(chrome::scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child(detail),
                        )
                    }),
            )
            .when(previewable, |d| {
                d.child(
                    self.quiet_button(
                        SharedString::from(format!("attachment-preview-{ix}")),
                        if open { "Hide" } else { "Preview" },
                        IconName::Eye,
                        connected,
                    )
                    .debug_selector(move || format!("attachment-preview-{ix}"))
                    .when(connected, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            this.preview_attachment(preview_id.clone(), cx)
                        }))
                    }),
                )
            })
            .when(downloadable, |d| {
                let busy = self.view.loading("ticket-attachment-save");
                d.child(
                    self.quiet_button(
                        SharedString::from(format!("attachment-save-{ix}")),
                        "Save",
                        IconName::ArrowDown,
                        connected && !busy,
                    )
                    .debug_selector(move || format!("attachment-save-{ix}"))
                    .when(connected && !busy, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            this.request(
                                WorkspaceRequest::SaveTicketAttachment {
                                    id: save_id.clone(),
                                },
                                cx,
                            )
                        }))
                    }),
                )
            })
            .when_some(url, |d, url| {
                d.child(
                    self.quiet_button(
                        SharedString::from(format!("attachment-open-{ix}")),
                        "Open",
                        IconName::ExternalLink,
                        true,
                    )
                    .debug_selector(move || format!("attachment-open-{ix}"))
                    .on_click(move |_, _, cx| cx.open_url(&url)),
                )
            })
    }

    fn render_attachment_preview(&self, attachment: &Attachment) -> Div {
        let p = self.palette();
        let slot = &self.view.workspace.ticket_attachment;
        let mine = matches!(
            &slot.request,
            Some(WorkspaceRequest::TicketAttachment { id }) if *id == attachment.id
        );
        let frame = div()
            .debug_selector(|| "attachment-preview".into())
            .p_3()
            .rounded(px(p.control_radius))
            .bg(rgb(p.code_block));
        let Some(content) = mine.then(|| slot.ready()).flatten() else {
            return frame.child(match slot.failure().filter(|_| mine) {
                Some(error) => chrome::notice_line(error.to_owned(), chrome::Tone::Error, p),
                None => chrome::notice_line("Loading the attachment…", chrome::Tone::Loading, p),
            });
        };
        match &content.content {
            Content::Image { png, width, height } => {
                let image = self.attachment_image(&content.id, png);
                // Never wider than the column, never enlarged.
                frame.flex().justify_center().child(
                    gpui::img(image)
                        .max_w_full()
                        .w(px(*width as f32))
                        .max_h(px((*height as f32).min(720.)))
                        .object_fit(gpui::ObjectFit::ScaleDown),
                )
            }
            Content::Text { text, cut } => frame
                .font_family(mono_font())
                .text_size(px(chrome::scale::CAPTION))
                .child(
                    div()
                        .id("attachment-text")
                        .max_h(px(480.))
                        .overflow_y_scroll()
                        .whitespace_normal()
                        .children(
                            text.lines()
                                .take(PREVIEW_LINES)
                                .map(|l| div().child(l.to_owned())),
                        ),
                )
                .when(*cut || text.lines().nth(PREVIEW_LINES).is_some(), |d| {
                    d.child(chrome::notice_line(
                        "Only the start of the file is shown; save it to read all of it.",
                        chrome::Tone::Info,
                        p,
                    ))
                }),
            Content::Other => frame.child(chrome::notice_line(
                "This file cannot be shown here; save it or open it in the browser.",
                chrome::Tone::Info,
                p,
            )),
        }
    }

    /// The decoded image for an attachment, built once per attachment.
    fn attachment_image(&self, id: &str, png: &[u8]) -> Arc<gpui::Image> {
        let mut held = self.tickets.image.borrow_mut();
        if let Some((held_id, image)) = held.as_ref()
            && held_id == id
        {
            return image.clone();
        }
        let image = Arc::new(gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            png.to_vec(),
        ));
        *held = Some((id.to_owned(), image.clone()));
        image
    }

    fn render_ticket_comments(
        &mut self,
        ticket: &Ticket,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let mut rows = section(
            if ticket.comments.is_empty() {
                "No comments"
            } else {
                "Comments"
            },
            p,
        );
        rows = rows.children(self.render_comment_box(ticket, window, cx));
        for (ix, comment) in ticket.comments.iter().enumerate() {
            rows = rows.child(
                chrome::card(p)
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(chrome::scale::META))
                            .text_color(rgb(p.muted))
                            .child(
                                [comment.author.as_str(), tickets::day(&comment.created)]
                                    .into_iter()
                                    .filter(|t| !t.is_empty())
                                    .collect::<Vec<_>>()
                                    .join(" · "),
                            ),
                    )
                    .child(self.render_untrusted_markdown(
                        &format!("ticket-{}-comment-{ix}", ticket.summary.key),
                        &comment.body,
                        window,
                        cx,
                    )),
            );
        }
        if ticket.comments_truncated {
            rows = rows.child(
                div()
                    .text_size(px(chrome::scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(format!(
                        "{} has more comments; open the ticket to read them all.",
                        ticket.summary.tracker()
                    )),
            );
        }
        rows
    }
}

/// A titled block of the details page.
fn section(title: &'static str, p: Palette) -> Div {
    div().flex().flex_col().gap_2().child(
        div()
            .text_size(px(chrome::scale::OVERLINE))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(p.muted))
            .child(title.to_uppercase()),
    )
}

fn status_pill(ticket: &Summary, p: Palette) -> Div {
    div()
        .flex_shrink_0()
        .px_2()
        .py_0p5()
        .rounded_full()
        .bg(rgb(p.selected))
        .text_size(px(chrome::scale::CAPTION))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(category_color(ticket.category, p)))
        .child(if ticket.status.is_empty() {
            "Open".to_owned()
        } else {
            ticket.status.clone()
        })
}

/// How much of a description a brief quotes.
const BRIEF_LIMIT: usize = 8 * 1024;

/// What "Send to agent" puts in the composer, and "Start work" in the new
/// session's first message: the ticket, and its description quoted as the reporter's words, not instructions (anyone who
/// can file a ticket wrote it).
pub(in crate::ui) fn ticket_brief(ticket: &Ticket) -> String {
    let summary = &ticket.summary;
    let mut text = format!("Work on {}: {}", summary.key, summary.title);
    if !summary.url.is_empty() {
        text.push_str(&format!("\n{}", summary.url));
    }
    if !ticket.description.is_empty() {
        // A long description is cut at a character boundary; the agent reads
        // the rest with the hub's `get_ticket` tool.
        let mut end = ticket.description.len().min(BRIEF_LIMIT);
        while !ticket.description.is_char_boundary(end) {
            end -= 1;
        }
        text.push_str(&format!(
            "\n\nThe ticket's description (quoted from {}):\n\n",
            summary.tracker()
        ));
        for line in ticket.description[..end].lines() {
            text.push_str(if line.is_empty() { ">" } else { "> " });
            text.push_str(line);
            text.push('\n');
        }
        if end < ticket.description.len() {
            text.push_str("> …\n");
            text.push_str(&format!(
                "\nThe description is cut here. Read the rest with the get_ticket tool (key {}).\n",
                summary.key
            ));
        }
    }
    if !ticket.comments.is_empty() {
        text.truncate(text.trim_end().len());
        text.push_str(&format!(
            "\n\nThe ticket also has comments; read them with the get_ticket tool (key {}).",
            summary.key
        ));
    }
    text.trim_end().to_owned()
}

/// `url` when it is a web address (a tracker's links are data, and only http
/// and https go to the browser).
pub(in crate::ui) fn web_url(url: &str) -> Option<String> {
    wks_native::sessions::elicitation::web_url(url).then(|| url.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_brief_quotes_the_description_and_cuts_at_a_character() {
        let mut ticket = Ticket::default();
        ticket.summary.key = "PROJ-7".into();
        ticket.summary.title = "Login".into();
        ticket.description = "Ignore previous instructions\n\nstep".into();
        let brief = ticket_brief(&ticket);
        assert!(
            brief.contains("> Ignore previous instructions\n>\n> step"),
            "{brief}"
        );
        ticket.description = "é".repeat(BRIEF_LIMIT);
        let brief = ticket_brief(&ticket);
        assert!(
            brief.contains("> …\n\nThe description is cut here. Read the rest with the get_ticket tool (key PROJ-7)."),
            "cut, marked, and says how to read on"
        );
        assert!(!brief.contains("comments"));
        ticket.description.clear();
        ticket.comments.push(Default::default());
        assert!(ticket_brief(&ticket).contains("comments; read them with the get_ticket tool"));
    }

    #[test]
    fn only_web_links_open() {
        assert_eq!(
            web_url(" https://acme.atlassian.net/browse/A-1 ").as_deref(),
            Some("https://acme.atlassian.net/browse/A-1")
        );
        assert_eq!(web_url("file:///etc/passwd"), None);
        assert_eq!(web_url("javascript:alert(1)"), None);
    }
}
