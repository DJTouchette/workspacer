//! Ticket changes agents ask for: a card above the composer of the session
//! that asks, and the list on the Tickets page. The card shows the whole
//! change as plain text, exactly as it would be sent, and pressing Approve
//! sends that revision once. An edit is saved and shown first, then approved
//! like any other. Nothing here takes the keyboard by itself, so a key meant
//! for the composer never decides anything.
use super::{
    ticket_writes::{Control, FieldUi, Form},
    tickets::web_url,
    *,
};
use crate::ui::shell::features;
use gpui::AnyElement;
use gpui_component::{Sizable, tooltip::Tooltip};
use wks_native::{
    requests::WorkspaceRequest,
    workspace::{
        ticket_proposals::{Change, Decide, Decision, Proposal, State, plain},
        ticket_writes::{Answer, FieldKind, Outcome},
    },
};

/// What approval does and does not cover, where proposals are listed.
const COVERS: &str = "Workspacer's own tools only let an agent propose: nothing is sent to the issue tracker until you approve it here. An agent that can use a signed-in acli or the tracker's API from its shell can still change tickets without asking.";

/// Decided proposals the page lists.
const DECIDED: usize = 20;

#[derive(Default)]
pub(in crate::ui) struct ProposalsUi {
    /// The proposal being edited.
    pub edit: Option<EditUi>,
    /// The one being rejected, and why.
    pub reject: Option<(String, Entity<InputState>)>,
    /// The decision on its way, and the slot's number before.
    sent: Option<(Decide, u64)>,
    /// Why the last decision about a proposal was not taken.
    pub note: Option<(String, String)>,
    /// Decided here: shown in the chat with what came of it until put away.
    pub kept: Option<String>,
    /// The page lists the decided ones too.
    decided: bool,
}

pub(in crate::ui) struct EditUi {
    pub id: String,
    /// What was shown when Edit was pressed.
    revision: String,
    change: Change,
    /// A comment's text, or a new ticket's description.
    pub text: Option<Entity<InputState>>,
    pub title: Option<Entity<InputState>>,
    parent: Option<Entity<InputState>>,
    /// The other fields, once the tracker said what they are.
    pub fields: Option<Vec<FieldUi>>,
    /// The form slot's number before it was asked.
    after: u64,
}

impl ProposalsUi {
    pub(super) fn fields(&mut self) -> Option<&mut Vec<FieldUi>> {
        self.edit.as_mut()?.fields.as_mut()
    }
}

impl EditUi {
    /// The change as the form has it now.
    fn change(&self, cx: &App) -> Change {
        let read = |input: &Option<Entity<InputState>>| {
            input
                .as_ref()
                .map(|i| i.read(cx).value().trim().to_owned())
                .unwrap_or_default()
        };
        let mut change = self.change.clone();
        let answers = match &mut change {
            Change::Comment { body, .. } => {
                *body = read(&self.text);
                return change;
            }
            Change::Move { fields, .. } => fields,
            Change::Create {
                title,
                description,
                parent,
                fields,
                ..
            } => {
                *title = read(&self.title);
                *description = read(&self.text);
                *parent = Some(read(&self.parent)).filter(|p| !p.is_empty());
                fields
            }
        };
        for field in self.fields.iter().flatten() {
            let id = &field.field.id;
            match field.answer(cx) {
                Some(answer) => {
                    answers.insert(id.clone(), answer);
                }
                // The switch is off for nobody as it is for no answer.
                None if matches!(field.control, Control::Me(false))
                    && answers.get(id) == Some(&Answer::Text("unassigned".into())) => {}
                None => {
                    answers.remove(id);
                }
            }
        }
        change
    }
}

/// How a proposal stands: a colour and a few words.
fn standing(proposal: &Proposal, p: Palette) -> (u32, String) {
    let on = proposal.tracker;
    let (tone, words) = match proposal.state {
        State::Pending => (p.warning, "Wants your approval"),
        State::Applying => return (p.accent, format!("Being sent to {on}")),
        State::Failed => return (p.error, format!("Not done: {on} refused it")),
        State::Uncertain => {
            return (p.warning, format!("May be in {on}: look before you decide"));
        }
        State::Applied if proposal.outcome.is_none() => {
            return (p.success, format!("Done, as you found in {on}"));
        }
        State::Applied => (p.success, "Done"),
        State::Rejected => (p.muted, "Rejected"),
        State::Dismissed => {
            return (p.muted, format!("Put away without an answer from {on}"));
        }
        State::Withdrawn => (p.muted, "Taken back by the agent"),
    };
    (tone, words.to_owned())
}

/// Agent text as it would be sent: no Markdown, no links, nothing hidden.
fn data(text: &str, p: Palette) -> Div {
    div()
        .w_full()
        .p_3()
        .rounded(px(p.control_radius))
        .bg(rgb(p.code_block))
        .border_1()
        .border_color(rgb(p.border))
        .text_size(px(chrome::scale::BODY))
        .text_color(rgb(p.prose))
        .whitespace_normal()
        .child(plain(text))
}

fn labelled(label: &str, value: impl IntoElement, p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_size(px(chrome::scale::META))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(p.muted))
                .child(plain(label)),
        )
        .child(value)
}

impl Workspace {
    /// All of them, newest first, with the last decision's answer in place
    /// of an older row.
    fn proposals(&self) -> Vec<&Proposal> {
        let slot = &self.view.workspace.ticket_proposals;
        let decided = self.view.workspace.ticket_decision.ready();
        slot.value
            .as_ref()
            .map(|list| &list.0)
            .into_iter()
            .flatten()
            .map(|row| match decided {
                Some(decided) if decided.id == row.id && decided.updated >= row.updated => decided,
                _ => row,
            })
            .collect()
    }

    /// How many wait for the user.
    pub(in crate::ui) fn proposals_waiting(&self) -> usize {
        self.proposals().iter().filter(|p| p.state.waits()).count()
    }

    fn decision_busy(&self) -> bool {
        self.tickets.proposals.sent.is_some() || self.view.loading("ticket-decision")
    }

    fn decide_proposal(&mut self, id: String, decision: Decision, cx: &mut Context<Self>) {
        if self.decision_busy() || !self.view.shell.connected {
            return;
        }
        let decide = Decide { id, decision };
        let after = self.view.workspace.ticket_decision.number;
        let request = WorkspaceRequest::TicketDecision(Box::new(decide.clone()));
        self.tickets.proposals.note = None;
        match self.controller.command(Command::Request(request.into())) {
            Ok(()) => self.tickets.proposals.sent = Some((decide, after)),
            Err(error) => {
                self.tickets.proposals.note = Some((decide.id, error.to_string()));
            }
        }
        cx.notify();
    }

    /// Take what the hub has answered since the last view.
    pub(in crate::ui) fn sync_ticket_proposals(
        &mut self,
        next: &View,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let slot = &next.workspace.ticket_decision;
        if let Some((_, after)) = &self.tickets.proposals.sent
            && !slot.is_loading()
            && slot.number > *after
        {
            let (decide, _) = self.tickets.proposals.sent.take().expect("checked above");
            let failed = slot.error.as_deref().map(|error| {
                if Outcome::failed(error).1 {
                    "The hub's answer was lost. What became of it shows here once the hub answers; approving again is safe.".to_owned()
                } else {
                    error.to_owned()
                }
            });
            let ui = &mut self.tickets.proposals;
            match failed {
                Some(error) => ui.note = Some((decide.id, error)),
                None => {
                    if ui.edit.as_ref().is_some_and(|e| e.id == decide.id) {
                        ui.edit = None;
                    }
                    if ui.reject.as_ref().is_some_and(|(id, _)| *id == decide.id) {
                        ui.reject = None;
                    }
                    if !matches!(decide.decision, Decision::Edit { .. }) {
                        ui.kept = Some(decide.id);
                    }
                }
            }
            // The hub says so too, but not on a connection that was lost.
            self.read_tickets(WorkspaceRequest::TicketProposals, cx);
            // A ticket on screen may just have changed.
            if let Some(key) = self.tickets.selected.clone() {
                self.read_tickets(WorkspaceRequest::Ticket { key }, cx);
            }
            cx.notify();
        }
        let slot = &next.workspace.ticket_proposal_form;
        if let Some(edit) = &mut self.tickets.proposals.edit
            && edit.fields.is_none()
            && slot.number > edit.after
            && matches!(&slot.request, Some(WorkspaceRequest::TicketProposalForm(change))
                if **change == edit.change)
            && let Some(form) = slot.ready()
        {
            let given = edit.change.fields().cloned().unwrap_or_default();
            edit.fields = Some(
                form.fields
                    .iter()
                    .filter(|f| {
                        f.kind != FieldKind::Unsupported
                            && (f.required || given.contains_key(&f.id))
                    })
                    .map(|field| {
                        let mut ui = FieldUi::new(field.clone(), window, cx);
                        if let Some(answer) = given.get(&field.id) {
                            ui.set(answer, window, cx);
                        }
                        ui
                    })
                    .collect(),
            );
        }
    }

    fn edit_proposal(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(proposal) = self.proposals().into_iter().find(|p| p.id == id).cloned() else {
            return;
        };
        let mut input = |text: &str, lines: Option<(usize, usize)>| {
            let text = text.to_owned();
            Some(cx.new(|cx| {
                let mut input = InputState::new(window, cx);
                if let Some((from, to)) = lines {
                    input = input.auto_grow(from, to);
                }
                input.set_value(text, window, cx);
                input
            }))
        };
        let (text, title, parent) = match &proposal.change {
            Change::Comment { body, .. } => (input(body, Some((3, 14))), None, None),
            Change::Move { .. } => (None, None, None),
            Change::Create {
                title,
                description,
                parent,
                ..
            } => (
                input(description, Some((4, 14))),
                input(title, None),
                parent.as_ref().and_then(|parent| input(parent, None)),
            ),
        };
        let asks = proposal.change.fields().is_some();
        let after = self.view.workspace.ticket_proposal_form.number;
        let ui = &mut self.tickets.proposals;
        ui.reject = None;
        ui.note = None;
        ui.edit = Some(EditUi {
            id: proposal.id,
            revision: proposal.revision,
            change: proposal.change.clone(),
            text,
            title,
            parent,
            fields: (!asks).then(Vec::new),
            after,
        });
        if asks {
            let change = Box::new(proposal.change);
            self.read_tickets(WorkspaceRequest::TicketProposalForm(change), cx);
        }
        cx.notify();
    }

    fn save_proposal(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = &self.tickets.proposals.edit else {
            return;
        };
        let (id, change) = (edit.id.clone(), edit.change(cx));
        let empty = match &change {
            Change::Comment { body, .. } => body.is_empty().then_some("Write a comment first."),
            Change::Create { title, .. } => title.is_empty().then_some("Write a title first."),
            Change::Move { .. } => None,
        };
        if let Some(why) = empty {
            self.tickets.proposals.note = Some((id, why.into()));
            cx.notify();
            return;
        }
        if change == edit.change {
            self.tickets.proposals.edit = None;
            cx.notify();
            return;
        }
        let revision = edit.revision.clone();
        self.decide_proposal(id, Decision::Edit { revision, change }, cx);
    }

    // ---- where they show ----

    /// Above the composer of the session that asks: the change that waits
    /// longest, or what came of the one just decided here. The next one waits
    /// for a press, so its Approve never lands under the pointer that has
    /// just approved another.
    pub(in crate::ui) fn render_session_proposals(
        &self,
        session: &Session,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let mine: Vec<&Proposal> = self
            .proposals()
            .into_iter()
            .filter(|p| p.session == session.id.as_str())
            .collect();
        let kept = self.tickets.proposals.kept.as_ref();
        let kept = mine
            .iter()
            .find(|p| Some(&p.id) == kept && !p.state.open())
            .copied();
        // Newest first: the last has waited longest.
        let waits = mine.iter().rev().find(|p| p.state.open()).copied();
        let first = kept.or(waits)?;
        let more = mine
            .iter()
            .filter(|p| p.state.open() && p.id != first.id)
            .count();
        let next = kept.is_some();
        let label = match more {
            _ if next => "Show the next ticket change".to_owned(),
            1 => "1 more ticket change from this session".to_owned(),
            n => format!("{n} more ticket changes from this session"),
        };
        let p = self.palette();
        // A tool or a question waits here too, with buttons of its own: one
        // line, so neither card pushes the other's out of reach.
        if session.approval.is_some() || session.questions.is_some() {
            return first
                .state
                .open()
                .then(|| self.render_proposal_line(first, cx));
        }
        Some(
            div()
                .debug_selector(|| "session-proposals".into())
                .occlude()
                .w_full()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    self.render_proposal(first, true, cx)
                        .shadow(chrome::floating_shadow(p)),
                )
                .when(more > 0, |d| {
                    d.child(
                        div().flex().child(
                            self.button("proposals-more", label, true)
                                .debug_selector(|| "proposals-more".into())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if next {
                                        this.tickets.proposals.kept = None;
                                        cx.notify();
                                    } else {
                                        this.show_proposals(window, cx)
                                    }
                                })),
                        ),
                    )
                }),
        )
    }

    fn render_proposal_line(&self, proposal: &Proposal, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        chrome::card(p)
            .debug_selector(|| "session-proposal-line".into())
            .occlude()
            .w_full()
            .flex_shrink_0()
            .px_3()
            .py_1()
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(chrome::scale::META))
            .child(status_dot(p.warning))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(format!("Ticket change waits: {}", proposal.headline())),
            )
            .child(
                self.quiet_button("proposal-review", "Review", IconName::ArrowRight, true)
                    .debug_selector(|| "proposal-review".into())
                    .on_click(cx.listener(|this, _, window, cx| this.show_proposals(window, cx))),
            )
    }

    /// The Tickets page at its list, where every proposal is.
    pub(in crate::ui) fn show_proposals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ask_window(window, cx, move |this, window, cx| {
            this.show_proposals(window, cx)
        }) {
            return;
        }
        self.tickets.selected = None;
        self.tickets.back.clear();
        if let Some(form) = &mut self.tickets.writes.create {
            form.open = false;
        }
        self.new_session = false;
        self.open_feature(Screen::Tickets, window, cx);
    }

    /// The count in the sidebar, while anything waits.
    pub(in crate::ui) fn render_proposals_chip(
        &self,
        rail: bool,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let waiting = self.proposals_waiting();
        if waiting == 0 {
            return None;
        }
        let p = self.palette();
        let tip: SharedString = match waiting {
            1 => "1 ticket change waits for your approval".into(),
            n => format!("{n} ticket changes wait for your approval").into(),
        };
        let id = if rail {
            "proposals-chip-rail"
        } else {
            "proposals-chip"
        };
        Some(
            chrome::interactive_control(div().id(id), p, true)
                .debug_selector(|| "proposals-chip".into())
                .h(px(control::HEIGHT_SM))
                .px_2()
                .rounded_full()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .bg(chrome::tonal(p, alpha::REST))
                .text_size(px(chrome::scale::META))
                .text_color(rgb(p.warning))
                .child(super::tickets::icon().size(px(icon_size::MD)))
                .child(waiting.to_string())
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_click(cx.listener(|this, _, window, cx| this.show_proposals(window, cx))),
        )
    }

    /// The Tickets page's list of them; nothing when there never was one.
    pub(super) fn render_proposals(&self, cx: &mut Context<Self>) -> Option<Div> {
        let all = self.proposals();
        if all.is_empty() {
            return None;
        }
        let p = self.palette();
        let kept = self.tickets.proposals.kept.as_deref();
        let showing = self.tickets.proposals.decided;
        let waiting = all.iter().filter(|p| p.state.open()).count();
        // The one just decided keeps its place, so another card's Approve
        // does not move up under the pointer.
        let (now, decided): (Vec<&Proposal>, Vec<&Proposal>) = all
            .into_iter()
            .partition(|p| p.state.open() || Some(p.id.as_str()) == kept);
        let heading = match waiting {
            0 => "Proposed by agents".to_owned(),
            n => format!("Proposed by agents · {n}"),
        };
        let mut section = div()
            .debug_selector(|| "ticket-proposals".into())
            .flex()
            .flex_col()
            .gap_3()
            .pb_2()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(chrome::scale::HEADING))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(heading),
                    )
                    .child(
                        div()
                            .debug_selector(|| "proposals-cover".into())
                            .text_size(px(chrome::scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(COVERS),
                    ),
            );
        if now.is_empty() {
            section = section.child(features::empty_note("Nothing waits for you.", p));
        }
        // The longest waiting first.
        for proposal in now.iter().rev() {
            section = section.child(self.render_proposal(proposal, false, cx));
        }
        if !decided.is_empty() {
            let label = if showing {
                "Hide decided"
            } else {
                "Show decided"
            };
            let icon = if showing {
                IconName::ChevronUp
            } else {
                IconName::ChevronDown
            };
            section = section.child(
                div().flex().child(
                    self.quiet_button("proposals-decided", label, icon, true)
                        .debug_selector(|| "proposals-decided".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            let ui = &mut this.tickets.proposals;
                            ui.decided = !ui.decided;
                            cx.notify();
                        })),
                ),
            );
            if showing {
                for proposal in decided.iter().take(DECIDED) {
                    section = section.child(self.render_proposal(proposal, false, cx));
                }
            }
        }
        Some(section)
    }

    // ---- one of them ----

    /// `chat`: above its session's composer, where who asks is plain.
    fn render_proposal(&self, proposal: &Proposal, chat: bool, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let id = proposal.id.clone();
        let (tone, words) = standing(proposal, p);
        let editing = self
            .tickets
            .proposals
            .edit
            .as_ref()
            .filter(|e| e.id == id && proposal.state.waits());
        let note = self.tickets.proposals.note.as_ref();
        let note = note.filter(|(of, _)| *of == id).map(|(_, text)| text);
        let selector = format!("proposal-{id}");
        let title = match &proposal.change {
            Change::Create { .. } => String::new(),
            _ => plain(&proposal.title),
        };
        let open = web_url(proposal.page()).map(|url| {
            self.quiet_button(
                SharedString::from(format!("proposal-open-{id}")),
                wks_native::workspace::tickets::open_label(proposal.tracker),
                IconName::ExternalLink,
                true,
            )
            .debug_selector(|| "proposal-open".into())
            .on_click(move |_, _, cx| cx.open_url(&url))
        });
        let close = (chat && !proposal.state.open()).then(|| {
            self.icon_button(
                SharedString::from(format!("proposal-close-{id}")),
                "Hide",
                IconName::Close,
                true,
            )
            .debug_selector(|| "proposal-close".into())
            .on_click(cx.listener(|this, _, _, cx| {
                this.tickets.proposals.kept = None;
                cx.notify();
            }))
        });
        chrome::card(p)
            .debug_selector(move || selector.clone())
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
                    .text_color(rgb(tone))
                    .child(status_dot(tone))
                    .child(div().flex_1().min_w_0().child(words))
                    .children(open)
                    .children(close),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(chrome::scale::HEADING))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(proposal.headline()),
                    )
                    .when(!title.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(px(chrome::scale::BODY))
                                .text_color(rgb(p.muted))
                                .child(title),
                        )
                    }),
            )
            .child(self.render_proposal_reason(proposal, chat, cx))
            .children(match editing {
                Some(edit) => self.render_proposal_form(edit, cx),
                None => self.render_proposal_change(proposal),
            })
            .when(proposal.edited, |d| {
                d.child(chrome::notice_line(
                    "Shown with your edits.",
                    chrome::Tone::Info,
                    p,
                ))
            })
            .children(self.render_proposal_outcome(proposal))
            .children(
                proposal
                    .decided_by
                    .as_ref()
                    .filter(|_| !proposal.state.open())
                    .map(|by| {
                        div()
                            .debug_selector(|| "proposal-decided-by".into())
                            .text_size(px(chrome::scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(by.words())
                    }),
            )
            .children(note.map(|text| {
                chrome::notice_line(text.clone(), chrome::Tone::Error, p)
                    .debug_selector(|| "proposal-note".into())
            }))
            .children(self.render_proposal_actions(proposal, editing.is_some(), cx))
    }

    fn render_proposal_reason(
        &self,
        proposal: &Proposal,
        chat: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let reason = div()
            .text_size(px(chrome::scale::BODY))
            .child(plain(&proposal.reason));
        if chat {
            return labelled("Why the agent asks", reason, p);
        }
        // Its session, when it is still there to go to.
        let session = self
            .view
            .sessions
            .roster
            .iter()
            .find(|s| s.id.as_str() == proposal.session)
            .map(|s| s.id.clone());
        let mut who = proposal.asker();
        if !proposal.project.is_empty() && who != proposal.project {
            who = format!("{who} · {}", plain(&proposal.project));
        }
        let ended = session.is_none();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(chrome::scale::META))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.muted))
                            .child(if ended {
                                format!("Asked by {who} (session ended)")
                            } else {
                                format!("Asked by {who}")
                            }),
                    )
                    .children(session.map(|session| {
                        self.quiet_button(
                            SharedString::from(format!("proposal-session-{}", proposal.id)),
                            "Open session",
                            IconName::ArrowRight,
                            true,
                        )
                        .debug_selector(|| "proposal-session".into())
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.pick_session(session.clone(), false, window, cx);
                            },
                        ))
                    })),
            )
            .child(reason)
    }

    /// Everything that would be sent, in words.
    fn render_proposal_change(&self, proposal: &Proposal) -> Vec<AnyElement> {
        let p = self.palette();
        let mut rows: Vec<AnyElement> = Vec::new();
        match &proposal.change {
            Change::Comment { body, .. } => {
                rows.push(
                    data(body, p)
                        .debug_selector(|| "proposal-text".into())
                        .into_any_element(),
                );
            }
            Change::Move { .. } => rows.push(
                div()
                    .debug_selector(|| "proposal-move".into())
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .text_size(px(chrome::scale::BODY))
                    .child(div().text_color(rgb(p.muted)).child(plain(&proposal.from)))
                    .child(
                        Icon::new(IconName::ArrowRight)
                            .size(px(icon_size::MD))
                            .text_color(rgb(p.muted)),
                    )
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(plain(&proposal.to)),
                    )
                    .into_any_element(),
            ),
            Change::Create {
                title,
                description,
                parent,
                ..
            } => {
                rows.push(labelled("Title", data(title, p), p).into_any_element());
                if let Some(parent) = parent {
                    rows.push(labelled("Parent", data(parent, p), p).into_any_element());
                }
                if !description.is_empty() {
                    rows.push(
                        labelled("Description", data(description, p), p)
                            .debug_selector(|| "proposal-text".into())
                            .into_any_element(),
                    );
                }
            }
        }
        for (name, value) in &proposal.fields {
            rows.push(labelled(name, data(value, p), p).into_any_element());
        }
        rows
    }

    fn render_proposal_form(&self, edit: &EditUi, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = self.palette();
        let busy = self.decision_busy();
        let field = |label: &'static str, selector: &str, input: &Entity<InputState>| {
            self.ticket_field(
                label,
                selector.into(),
                Input::new(input).small().disabled(busy),
            )
            .into_any_element()
        };
        let mut rows = Vec::new();
        if let Some(title) = &edit.title {
            rows.push(field("Title", "proposal-edit-title", title));
        }
        if let Some(parent) = &edit.parent {
            rows.push(field("Parent", "proposal-edit-parent", parent));
        }
        if let Some(text) = &edit.text {
            let label = match edit.change {
                Change::Comment { .. } => "Comment",
                _ => "Description",
            };
            rows.push(field(label, "proposal-edit-text", text));
        }
        match &edit.fields {
            Some(fields) if fields.is_empty() && rows.is_empty() => rows.push(
                chrome::notice_line(
                    "This move has nothing to edit. To send the ticket elsewhere, reject it and move the ticket yourself.",
                    chrome::Tone::Info,
                    p,
                )
                .into_any_element(),
            ),
            Some(fields) => rows.extend(
                self.render_ticket_fields(fields, Form::Proposal, busy, cx)
                    .into_iter()
                    .map(IntoElement::into_any_element),
            ),
            None => {
                let slot = &self.view.workspace.ticket_proposal_form;
                let failed = slot.failure().filter(|_| slot.number > edit.after);
                rows.push(
                    match failed {
                        Some(error) => chrome::notice_line(
                            format!("The other fields stay as proposed: {error}"),
                            chrome::Tone::Warning,
                            p,
                        ),
                        None => chrome::notice_line(
                            "Reading the fields from the tracker…",
                            chrome::Tone::Loading,
                            p,
                        ),
                    }
                    .into_any_element(),
                );
            }
        }
        rows
    }

    /// What the tracker or the user said about it.
    fn render_proposal_outcome(&self, proposal: &Proposal) -> Option<Div> {
        let p = self.palette();
        let (text, tone) = match (&proposal.outcome, proposal.state) {
            (_, State::Applying) => (
                format!("{} has not answered yet.", proposal.tracker),
                chrome::Tone::Loading,
            ),
            (_, State::Rejected) if proposal.rejection.is_empty() => return None,
            (_, State::Rejected) => (
                format!("You told the agent: {}", proposal.rejection),
                chrome::Tone::Info,
            ),
            (Some(Outcome::Done { key }), _) => (
                match &proposal.change {
                    Change::Comment { .. } => format!("Posted on {key}."),
                    Change::Move { .. } => format!("{key} is now in {}.", plain(&proposal.to)),
                    Change::Create { .. } => format!("Created {key}."),
                },
                chrome::Tone::Success,
            ),
            (Some(Outcome::Refused(message)), _) => (message.clone(), chrome::Tone::Error),
            (Some(Outcome::NeedsTracker { message, .. }), _) => {
                (message.clone(), chrome::Tone::Error)
            }
            (Some(Outcome::Uncertain { message, .. }), _) => {
                (message.clone(), chrome::Tone::Warning)
            }
            (None, _) => return None,
        };
        Some(chrome::notice_line(text, tone, p).debug_selector(|| "proposal-outcome".into()))
    }

    fn render_proposal_actions(
        &self,
        proposal: &Proposal,
        editing: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !proposal.state.waits() {
            return None;
        }
        let p = self.palette();
        let id = proposal.id.clone();
        let ready = !self.decision_busy() && self.view.shell.connected;
        let row = || div().flex().flex_wrap().items_center().gap_2();
        let key = |what: &str| SharedString::from(format!("proposal-{what}-{id}"));
        let send = |this: &mut Self, id: &str, decision: Decision, cx: &mut Context<Self>| {
            this.decide_proposal(id.to_owned(), decision, cx)
        };
        if proposal.state == State::Uncertain {
            let resolve = |done: bool| {
                let id = id.clone();
                cx.listener(move |this, _: &gpui::ClickEvent, _, cx| {
                    send(this, &id, Decision::Resolve { done }, cx)
                })
            };
            let (yes, no) = (resolve(true), resolve(false));
            return Some(
                row()
                    .child(
                        self.button(
                            key("done"),
                            match proposal.tracker {
                                "GitLab" => "It is in GitLab",
                                "Gitea" => "It is in Gitea",
                                "GitHub" => "It is in GitHub",
                                _ => "It is in Jira",
                            },
                            ready,
                        )
                        .debug_selector(|| "proposal-done".into())
                        .when(ready, |d| d.on_click(yes)),
                    )
                    .child(
                        self.button(key("dismiss"), "Put away", ready)
                            .debug_selector(|| "proposal-dismiss".into())
                            .when(ready, |d| d.on_click(no)),
                    ),
            );
        }
        if editing {
            return Some(
                row()
                    .child(
                        self.primary_button(key("save"), "Save changes", ready)
                            .debug_selector(|| "proposal-save".into())
                            .when(ready, |d| {
                                d.on_click(cx.listener(|this, _, _, cx| this.save_proposal(cx)))
                            }),
                    )
                    .child(
                        self.button(key("cancel"), "Cancel", ready)
                            .debug_selector(|| "proposal-cancel".into())
                            .when(ready, |d| {
                                d.on_click(cx.listener(|this, _, _, cx| {
                                    this.tickets.proposals.edit = None;
                                    this.tickets.proposals.note = None;
                                    cx.notify();
                                }))
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(chrome::scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child("You approve it after you have seen the result."),
                    ),
            );
        }
        let rejecting = self.tickets.proposals.reject.as_ref();
        if let Some((_, reason)) = rejecting.filter(|(of, _)| *of == id) {
            let input = reason.clone();
            let of = id.clone();
            return Some(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .debug_selector(|| "proposal-reject-reason".into())
                            .child(Input::new(reason).small().disabled(!ready)),
                    )
                    .child(
                        row()
                            .child(
                                self.danger_button(key("reject-send"), "Reject", ready)
                                    .debug_selector(|| "proposal-reject-send".into())
                                    .when(ready, |d| {
                                        d.on_click(cx.listener(move |this, _, _, cx| {
                                            let reason = input.read(cx).value().trim().to_owned();
                                            send(this, &of, Decision::Reject { reason }, cx)
                                        }))
                                    }),
                            )
                            .child(
                                self.button(key("reject-cancel"), "Cancel", ready)
                                    .debug_selector(|| "proposal-reject-cancel".into())
                                    .when(ready, |d| {
                                        d.on_click(cx.listener(|this, _, _, cx| {
                                            this.tickets.proposals.reject = None;
                                            cx.notify();
                                        }))
                                    }),
                            ),
                    ),
            );
        }
        let sending = matches!(&self.tickets.proposals.sent,
            Some((decide, _)) if decide.id == id);
        let label = match (&proposal.change, proposal.state) {
            _ if sending => "Sending…",
            (_, State::Failed) => "Approve again",
            (Change::Comment { .. }, _) => "Approve and post",
            (Change::Move { .. }, _) => "Approve and move",
            (Change::Create { .. }, _) => "Approve and create",
        };
        let (of, revision) = (id.clone(), proposal.revision.clone());
        let (edit, reject) = (id.clone(), id.clone());
        Some(
            row()
                .child(
                    self.primary_button(key("approve"), label, ready)
                        .debug_selector(|| "proposal-approve".into())
                        .when(ready, |d| {
                            d.on_click(cx.listener(move |this, _, _, cx| {
                                let revision = revision.clone();
                                send(this, &of, Decision::Approve { revision }, cx)
                            }))
                        }),
                )
                .child(
                    self.button(key("edit"), "Edit", ready)
                        .debug_selector(|| "proposal-edit".into())
                        .when(ready, |d| {
                            d.on_click(cx.listener(move |this, _, window, cx| {
                                this.edit_proposal(&edit, window, cx)
                            }))
                        }),
                )
                .child(
                    self.button(key("reject"), "Reject…", ready)
                        .debug_selector(|| "proposal-reject".into())
                        .when(ready, |d| {
                            d.on_click(cx.listener(move |this, _, window, cx| {
                                let input = cx.new(|cx| {
                                    InputState::new(window, cx)
                                        .placeholder("Tell the agent why (optional)")
                                });
                                input.update(cx, |input, cx| input.focus(window, cx));
                                this.tickets.proposals.reject = Some((reject.clone(), input));
                                cx.notify();
                            }))
                        }),
                )
                .child(
                    div()
                        .text_size(px(chrome::scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child(format!(
                            "Nothing changes in {} until you approve.",
                            proposal.tracker
                        )),
                ),
        )
    }
}
