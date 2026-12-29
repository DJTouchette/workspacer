//! What is left to do once the session's pull request is merged: move its
//! tickets to Done, archive the session, and bring the project's main up to
//! date; or bring the session back from Done, where the hub moves it. On the Pull request page and on the card that told the agent.
use super::*;
use wks_native::{
    kernel::methods,
    requests::WorkspaceRequest,
    sessions::{requests::TriageChange, session_references::Kind},
    workspace::pull_requests::Link,
};

/// Buttons for more tickets than this would bury the others.
const MAX_TICKETS: usize = 3;

#[derive(Default)]
pub(in crate::ui) struct MergedUi {
    /// The ticket being moved to Done: its moves are being read.
    finishing: Option<String>,
    /// Tickets moved from here.
    finished: Vec<String>,
    /// The last `git-update-default` answer used.
    updated: u64,
    /// The session whose tickets' tracker was asked for.
    asked: Option<String>,
}

impl MergedUi {
    /// A move sent by [`Workspace::move_started_ticket`] landed: true when it
    /// was one of these, which say so.
    pub fn moved(&self, key: &str) -> bool {
        self.finished.iter().any(|k| k == key)
    }

    /// It did not land: offer it again.
    pub fn not_moved(&mut self, key: &str) {
        self.finished.retain(|k| k != key);
    }
}

impl Workspace {
    /// The open session and its pull request, when that is merged.
    fn merged_link(&self) -> Option<(&Session, &Link)> {
        let session = self.selected_session()?;
        let link = session.pull_request.as_ref()?;
        let here = wks_native::topology::federation::host_of(session.id.as_str()).is_none();
        (here && link.state == "merged" && !link.review).then_some((session, link))
    }

    /// Called with every view.
    pub(in crate::ui) fn sync_merged(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let update = &self.view.workspace.git_update_default;
        if !update.is_loading() && update.number > self.extras.merged.updated {
            self.extras.merged.updated = update.number;
            self.extras.notice = match (update.failure(), update.ready()) {
                (Some(error), _) => error.to_owned(),
                (None, Some(done)) => done.summary(),
                (None, None) => String::new(),
            };
        }
        // Whether the tracker takes changes decides if a ticket is offered.
        let about = self.merged_link().and_then(|(session, _)| {
            let ticket = session.references.iter().any(|r| r.kind == Kind::Ticket);
            ticket.then(|| session.id.to_string())
        });
        if let Some(id) = about
            && self.view.shell.connected
            && self.view.workspace.ticket_providers.status().is_none()
            && self.extras.merged.asked.as_ref() != Some(&id)
        {
            self.extras.merged.asked = Some(id);
            self.read_tickets(WorkspaceRequest::TicketProviders, cx);
        }
        self.finish_ticket(window, cx);
    }

    /// The tracker listed the ticket's moves: make the one to Done.
    fn finish_ticket(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.extras.merged.finishing.clone() else {
            return;
        };
        let slot = &self.view.workspace.ticket_moves;
        if slot.is_loading()
            || !matches!(&slot.request, Some(WorkspaceRequest::TicketMoves { key: k }) if *k == key)
        {
            return;
        }
        self.extras.merged.finishing = None;
        if let Some(error) = slot.failure() {
            self.extras.notice = format!("{key} was not moved. {error}");
            return;
        }
        let Some(moves) = slot.ready() else { return };
        match moves.finishes().cloned() {
            Some(mv) if !mv.asks() => {
                self.extras.merged.finished.push(key.clone());
                self.move_started_ticket(key, &mv, cx);
            }
            // Its form asks for more, and lives on the ticket.
            Some(mv) => {
                self.show_ticket(key.clone(), window, cx);
                self.extras.notice = format!(
                    "Moving {key} to {} needs more: use Move on the ticket.",
                    mv.status
                );
            }
            None => {
                self.extras.notice =
                    format!("{key} has no move to Done from its status. It may be done already.");
            }
        }
    }

    /// Nothing until it is merged. `place` keeps the ids of two apart.
    pub(in crate::ui) fn render_merged_offers(
        &self,
        place: &str,
        url: &str,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let (session, link) = self.merged_link().filter(|(_, link)| link.url == url)?;
        let connected = self.view.shell.connected && !self.demo;
        let named = |what: &str| SharedString::from(format!("{place}-{what}"));
        let mut row = vec![];
        if self.can_write_tickets() && self.view.may_call(methods::TICKETS_TRANSITION) {
            let tickets = session.references.iter().filter(|r| {
                r.kind == Kind::Ticket && !self.extras.merged.finished.contains(&r.key)
            });
            for ticket in tickets.take(MAX_TICKETS) {
                let key = ticket.key.clone();
                let ready = connected && self.extras.merged.finishing.is_none();
                row.push(
                    self.button_style(
                        named(&format!("done-{key}")),
                        format!("Move {key} to Done"),
                        ready,
                        false,
                    )
                    .debug_selector(|| "merged-ticket-done".into())
                    .when(ready, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            this.extras.merged.finishing = Some(key.clone());
                            this.request(WorkspaceRequest::TicketMoves { key: key.clone() }, cx);
                        }))
                    }),
                );
            }
        }
        if self.moved_by_merge(session.id.as_str()) && self.triage_available() {
            let id = session.id.to_string();
            row.push(
                self.button_style(named("bring-back"), "Bring back from Done", true, false)
                    .debug_selector(|| "merged-bring-back".into())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let session = id.clone();
                        this.change_triage(TriageChange::Restore { session }, cx)
                    })),
            );
        }
        if !self.archived(session.id.as_str()) {
            let id = session.id.clone();
            row.push(
                self.button_style(named("archive"), "Archive session", connected, false)
                    .debug_selector(|| "merged-archive".into())
                    .when(connected, |d| {
                        d.on_click(cx.listener(move |this, _, window, cx| {
                            this.archive_from_ui(id.as_str(), window, cx)
                        }))
                    }),
            );
        }
        if self.view.may_call(methods::GIT_UPDATE_DEFAULT) {
            let updating = self.view.loading("git-update-default");
            let ready = connected && !updating;
            // The hub knows the default branch; the usual names can be said.
            let label = match link.target_branch.as_str() {
                _ if updating => "Updating…".to_owned(),
                name @ ("main" | "master") => format!("Update {name}"),
                _ => "Update the default branch".to_owned(),
            };
            let cwd = match session.project_cwd.is_empty() {
                true => session.cwd.to_string(),
                false => session.project_cwd.clone(),
            };
            row.push(
                self.button_style(named("update-main"), label, ready, false)
                    .debug_selector(|| "merged-update-main".into())
                    .when(ready, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            this.request(WorkspaceRequest::UpdateDefault { cwd: cwd.clone() }, cx)
                        }))
                    }),
            );
        }
        (!row.is_empty()).then(|| div().flex().flex_wrap().gap_2().children(row))
    }
}
