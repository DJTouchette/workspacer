//! "Start work" on a ticket: the New session form, filled in from the ticket
//! for the user to review. Nothing starts until they press Start. The ticket
//! goes along with the launch itself (`launch.spawn {references}`), so the
//! session is about it from its first moment.
use super::*;
use crate::ui::workspace::tickets::{ticket_brief, web_url};
use wks_native::{
    sessions::session_references::{Attach, Kind},
    workspace::tickets::Ticket,
};

/// Bytes of a session name made from a ticket.
const LABEL: usize = 100;
/// Characters of a reference's title the hub takes.
const TITLE: usize = 300;

/// What the open form was filled in with.
pub(in crate::ui) struct TicketStart {
    key: String,
    title: String,
    /// The session gets the ticket attached; the user can drop it.
    attach: Option<Attach>,
    /// This launch's worktree choice: on for a ticket, whatever the project
    /// remembers, and never remembered itself.
    pub worktree: bool,
    /// The message as filled in, to tell the user's edits from it.
    brief: String,
}

/// The project a ticket belongs to: `PROJ` for `PROJ-7`.
fn project_key(key: &str) -> &str {
    key.rsplit_once('-').map_or(key, |(project, _)| project)
}

fn label(key: &str, title: &str) -> String {
    let text = format!("{key} {title}");
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    wks_native::conversation::presentation::head(&text, LABEL)
        .trim_end()
        .to_owned()
}

fn attachment(ticket: &Ticket) -> Attach {
    let summary = &ticket.summary;
    Attach {
        kind: Some(Kind::Ticket),
        key: Some(summary.key.clone()),
        url: web_url(&summary.url),
        title: Some(summary.title.chars().take(TITLE).collect()),
    }
}

impl Workspace {
    /// This connection can start a session now.
    pub(in crate::ui) fn can_start_ticket(&self) -> bool {
        self.view.shell.connected
            && !self.demo
            && !self.launch_busy()
            && self
                .view
                .may_call(wks_native::kernel::methods::LAUNCH_SPAWN)
    }

    /// Open the New session form for `ticket`: named after it, in a worktree
    /// of its own, with the ticket as the first message, in the folder last
    /// used for its Jira project.
    pub(in crate::ui) fn start_ticket(
        &mut self,
        ticket: &Ticket,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_start_ticket() {
            return;
        }
        self.show_new_session(window, cx);
        // A worktree and the ticket need a direct launch on this machine.
        self.extras.launch_host = HostChoice::Local;
        self.extras.launch_queue = false;
        let summary = &ticket.summary;
        let name = label(&summary.key, &summary.title);
        self.label
            .update(cx, |input, cx| input.set_value(name, window, cx));
        let brief = ticket_brief(ticket);
        // A message the user was already writing is kept above the ticket.
        let draft = self.prompt.read(cx).value().trim_end().to_owned();
        let message = if draft.is_empty() {
            brief.clone()
        } else {
            format!("{draft}\n\n{brief}")
        };
        self.prompt
            .update(cx, |input, cx| input.set_value(message, window, cx));
        self.tickets.start = Some(TicketStart {
            key: summary.key.clone(),
            title: summary.title.clone(),
            attach: Some(attachment(ticket)),
            worktree: true,
            brief,
        });
        let folder = self
            .settings
            .ticket_project(&self.project_scope, project_key(&summary.key))
            .map(str::to_owned);
        if let Some(folder) = folder {
            self.select_project(&folder, window, cx);
        }
        cx.notify();
    }

    /// The form opens for something else: take back what the ticket filled
    /// in, except a message the user has edited.
    pub(in crate::ui) fn drop_ticket_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(start) = self.tickets.start.take() else {
            return;
        };
        self.label
            .update(cx, |input, cx| input.set_value("", window, cx));
        if self.prompt.read(cx).value().as_ref() == start.brief {
            self.prompt
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    /// The session started in `folder`: the next ticket of this Jira project
    /// starts there too.
    pub(in crate::ui) fn ticket_started(
        &mut self,
        folder: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(start) = &self.tickets.start else {
            return;
        };
        if wks_native::launch::absolute_directory(folder) {
            let project = project_key(&start.key).to_owned();
            self.settings
                .set_ticket_project(&self.project_scope, &project, folder);
            self.save_settings(cx);
        }
        self.drop_ticket_start(window, cx);
    }

    /// What the launch attaches to its session.
    pub(in crate::ui) fn launch_references(&self) -> Vec<Attach> {
        self.tickets
            .start
            .iter()
            .filter_map(|start| start.attach.clone())
            .collect()
    }

    /// The form's line for the ticket: what the session is about, and a way
    /// to leave it out.
    pub(super) fn render_launch_ticket(&self, busy: bool, cx: &mut Context<Self>) -> Option<Div> {
        let start = self.tickets.start.as_ref()?;
        start.attach.as_ref()?;
        let p = self.palette();
        // The work queue and other machines take no ticket.
        let direct = self.queued_launch().is_none();
        Some(
            div()
                .debug_selector(|| "launch-ticket".into())
                .w_full()
                .max_w(px(PANEL_WIDTH))
                .px_3()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    crate::ui::workspace::tickets::icon()
                        .size(px(icon_size::MD))
                        .flex_shrink_0()
                        .text_color(rgb(p.muted)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .truncate()
                                .text_size(px(chrome::scale::BODY))
                                .font_weight(FontWeight::MEDIUM)
                                .child(label(&start.key, &start.title)),
                        )
                        .child(
                            div()
                                .text_size(px(chrome::scale::META))
                                .text_color(rgb(if direct { p.muted } else { p.warning }))
                                .child(if direct {
                                    "Attached to the session when it starts."
                                } else {
                                    "Not attached: a queued session, or one on another machine, starts without it."
                                }),
                        ),
                )
                .child(
                    self.icon_button(
                        "launch-ticket-remove",
                        "Don't attach the ticket",
                        IconName::Close,
                        !busy,
                    )
                    .debug_selector(|| "launch-ticket-remove".into())
                    .when(!busy, |d| {
                        d.on_click(cx.listener(|this, _, _, cx| {
                            if let Some(start) = &mut this.tickets.start {
                                start.attach = None;
                            }
                            cx.notify();
                        }))
                    }),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ticket_names_its_session_and_project() {
        assert_eq!(label("PROJ-7", " Fix\n login "), "PROJ-7 Fix login");
        assert_eq!(label("PROJ-7", ""), "PROJ-7");
        assert!(label("PROJ-7", &"é".repeat(200)).len() <= LABEL);
        assert_eq!(project_key("PROJ-7"), "PROJ");
        assert_eq!(project_key("A_B-12"), "A_B");
        let mut ticket = Ticket::default();
        ticket.summary.key = "PROJ-7".into();
        ticket.summary.title = "é".repeat(400);
        ticket.summary.url = "javascript:alert(1)".into();
        let attach = attachment(&ticket);
        assert_eq!(attach.url, None, "the hub would refuse the launch");
        assert_eq!(attach.title.unwrap().chars().count(), TITLE);
    }
}
