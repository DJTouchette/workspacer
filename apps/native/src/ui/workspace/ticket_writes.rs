//! Changing tickets from the Tickets page: the comment box, the status menu,
//! "New ticket" and what came of each. Pressing the button is the approval.
//! The hub takes changes from the server's owner only and says so
//! (`canWrite`); everyone else sees no controls. A draft stays until the
//! tracker has taken it, and nothing is ever sent again by itself.
use super::{tickets::web_url, *};
use crate::ui::launch::PickerItem;
use gpui::{AnyElement, ClickEvent, Pixels, Point, Subscription};
use gpui_component::{
    Disableable, Sizable,
    input::InputEvent,
    select::{Select, SelectEvent, SelectState},
    switch::Switch,
};
use std::collections::HashMap;
use wks_native::{
    kernel::methods,
    requests::WorkspaceRequest,
    workspace::{
        ticket_writes::{
            self, Answer, Answers, Change, Field, FieldKind, Move, Outcome, Presence, Write,
        },
        tickets::{self, Ticket},
    },
};

type Picker = Entity<SelectState<SearchableVec<PickerItem>>>;

/// Typing in the project search pauses this long before the tracker is asked.
const SEARCH_AFTER: std::time::Duration = std::time::Duration::from_millis(300);
const MENU_WIDTH: f32 = 280.;

#[derive(Default)]
pub(in crate::ui) struct TicketWrites {
    /// A comment being written, by ticket.
    pub comments: HashMap<String, Entity<InputState>>,
    /// The open status menu: its ticket and where it hangs.
    pub menu: Option<(String, Point<Pixels>)>,
    /// A move that needs answers first.
    pub moving: Option<MoveUi>,
    /// The New ticket form; kept while closed, with its draft.
    pub create: Option<CreateUi>,
    /// The change in flight from this window, and the slot's number before.
    sent: Option<(Write, u64)>,
    /// The last change whose answer was lost on the way from the hub. Sent
    /// again unchanged it keeps its request id, so the hub answers rather
    /// than repeats it.
    lost: Option<Write>,
    pub note: Option<(Place, Note)>,
    /// The move a session's launch made, and the slot's number before.
    launch: Option<(Write, u64)>,
}

/// Where a result shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Place {
    Comment(String),
    Ticket(String),
    Create,
}

#[derive(Clone, Debug)]
pub(in crate::ui) struct Note {
    pub text: String,
    tone: chrome::Tone,
    /// The tracker's page, when the rest is up to the user there.
    url: Option<String>,
}

pub(in crate::ui) struct MoveUi {
    key: String,
    mv: Move,
    pub fields: Vec<FieldUi>,
}

pub(in crate::ui) struct FieldUi {
    pub field: Field,
    pub control: Control,
}

/// The form a row of fields belongs to.
#[derive(Clone, Copy)]
pub(super) enum Form {
    Move,
    Create,
    /// The proposal being edited.
    Proposal,
}

pub(in crate::ui) enum Control {
    Text(Entity<InputState>),
    Select(Picker),
    /// A person: the user, or nobody.
    Me(bool),
}

pub(in crate::ui) struct CreateUi {
    pub open: bool,
    pub project: String,
    pub issue_type: String,
    projects: Picker,
    types: Picker,
    search: Entity<InputState>,
    searching: Option<Task<()>>,
    pub title: Entity<InputState>,
    parent: Entity<InputState>,
    pub description: Entity<InputState>,
    pub fields: Vec<FieldUi>,
    /// The last answers taken from the projects, types and form slots.
    seen: (u64, u64, u64),
    _watch: [Subscription; 3],
}

fn picker(
    kind: &'static str,
    options: impl IntoIterator<Item = (String, String)>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Picker {
    let items: Vec<_> = options
        .into_iter()
        .map(|(id, name)| PickerItem::new(id, name, kind))
        .collect();
    cx.new(|cx| SelectState::new(SearchableVec::new(items), None, window, cx).searchable(true))
}

fn fill_picker(
    picker: &Picker,
    kind: &'static str,
    options: Vec<(String, String)>,
    chosen: &String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    picker.update(cx, |picker, cx| {
        let items: Vec<_> = options
            .into_iter()
            .map(|(id, name)| PickerItem::new(id, name, kind))
            .collect();
        picker.set_items(SearchableVec::new(items), window, cx);
        picker.set_selected_value(chosen, window, cx);
    });
}

impl FieldUi {
    pub(super) fn new(field: Field, window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let control = match field.kind {
            FieldKind::Select => Control::Select(picker(
                "ticket-option",
                field.options.iter().map(|o| (o.id.clone(), o.name.clone())),
                window,
                cx,
            )),
            FieldKind::User => Control::Me(field.required),
            kind => Control::Text(cx.new(|cx| {
                let input = InputState::new(window, cx);
                match kind {
                    FieldKind::LongText => input.auto_grow(3, 12).placeholder("Markdown"),
                    FieldKind::Labels => input.placeholder("Labels, separated by spaces"),
                    _ => input,
                }
            })),
        };
        Self { field, control }
    }

    /// Fill in what was answered before.
    pub(super) fn set(
        &mut self,
        answer: &Answer,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let text = match answer {
            Answer::Text(text) => text.clone(),
            Answer::List(words) => words.join(" "),
        };
        match &mut self.control {
            Control::Text(input) => input.update(cx, |i, cx| i.set_value(text, window, cx)),
            Control::Select(picker) => {
                picker.update(cx, |p, cx| p.set_selected_value(&text, window, cx))
            }
            Control::Me(on) => *on = text == "me",
        }
    }

    pub(super) fn answer(&self, cx: &App) -> Option<Answer> {
        match &self.control {
            Control::Text(input) => {
                let text = input.read(cx).value().trim().to_owned();
                if text.is_empty() {
                    None
                } else if self.field.kind == FieldKind::Labels {
                    let words = text.split([' ', ',']).filter(|w| !w.is_empty());
                    Some(Answer::List(words.map(str::to_owned).collect()))
                } else {
                    Some(Answer::Text(text))
                }
            }
            Control::Select(picker) => picker.read(cx).selected_value().cloned().map(Answer::Text),
            Control::Me(on) => on.then(|| Answer::Text("me".into())),
        }
    }
}

fn answers(fields: &[FieldUi], cx: &App) -> Answers {
    fields
        .iter()
        .filter_map(|f| Some((f.field.id.clone(), f.answer(cx)?)))
        .collect()
}

/// The required fields this has a control for, and the assignee when the
/// form takes one.
fn shown(fields: &[Field], assignee: bool) -> impl Iterator<Item = &Field> {
    fields.iter().filter(move |f| {
        f.kind != FieldKind::Unsupported
            && (f.required || assignee && f.kind == FieldKind::User && f.id == "assignee")
    })
}

fn request_id() -> Option<String> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).ok()?;
    Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// What a finished change says, unless it was made.
fn note(outcome: &Outcome) -> Option<Note> {
    let (text, tone, url) = match outcome {
        Outcome::Done { .. } => return None,
        Outcome::Refused(message) => (message, chrome::Tone::Error, ""),
        Outcome::NeedsTracker { message, url } => (message, chrome::Tone::Warning, url.as_str()),
        Outcome::Uncertain { message, url } => (message, chrome::Tone::Warning, url.as_str()),
    };
    Some(Note {
        text: text.clone(),
        tone,
        url: web_url(url),
    })
}

/// How a write's slot answered `sent`; `None` while it has not. `true`: the
/// hub's answer was lost, so its request id still asks about this change.
fn settled(
    slot: &wks_native::requests::Slot<Outcome, WorkspaceRequest>,
    sent: &(Write, u64),
) -> Option<(Outcome, bool)> {
    if slot.is_loading() || slot.number <= sent.1 {
        return None;
    }
    let mine = matches!(&slot.request, Some(WorkspaceRequest::TicketWrite(write))
        if write.request_id == sent.0.request_id);
    Some(match (&slot.error, &slot.value) {
        // Another window's change took the slot before this one was read.
        _ if !mine => Outcome::failed("outcome unknown"),
        (Some(error), _) => Outcome::failed(error),
        (None, Some(outcome)) => (Outcome::clone(outcome), false),
        (None, None) => Outcome::failed("outcome unknown"),
    })
}

impl Workspace {
    /// The user may comment on, move and create tickets here now.
    pub(in crate::ui) fn can_write_tickets(&self) -> bool {
        self.view.shell.connected
            && self.view.may_call(methods::TICKETS_COMMENT)
            && self
                .view
                .workspace
                .ticket_providers
                .value
                .as_ref()
                .is_some_and(|all| {
                    all.0
                        .iter()
                        .any(|t| t.can_write && t.available && t.signed_in)
                })
    }

    fn ticket_write_busy(&self) -> bool {
        self.tickets.writes.sent.is_some() || self.view.loading("ticket-write")
    }

    /// Send one change. `false`: it was not sent.
    fn send_ticket_write(&mut self, place: Place, change: Change, cx: &mut Context<Self>) -> bool {
        if self.ticket_write_busy() || !self.can_write_tickets() {
            return false;
        }
        let request_id = match self.tickets.writes.lost.take() {
            Some(lost) if lost.change == change => Some(lost.request_id),
            _ => request_id(),
        };
        let after = self.view.workspace.ticket_write.number;
        let refused = |text: String| Note {
            text,
            tone: chrome::Tone::Error,
            url: None,
        };
        self.tickets.writes.note = None;
        cx.notify();
        let Some(request_id) = request_id else {
            let note = refused("This computer has no randomness to name the change with.".into());
            self.tickets.writes.note = Some((place, note));
            return false;
        };
        let write = Write {
            request_id,
            change,
            launch: false,
        };
        let request = WorkspaceRequest::TicketWrite(Box::new(write.clone()));
        match self.controller.command(Command::Request(request.into())) {
            Ok(()) => {
                self.tickets.writes.sent = Some((write, after));
                true
            }
            Err(error) => {
                self.tickets.writes.note = Some((place, refused(error.to_string())));
                false
            }
        }
    }

    /// A read behind the page: it leaves the page's notice alone.
    pub(super) fn read_tickets(&mut self, request: WorkspaceRequest, cx: &mut Context<Self>) {
        self.command(Command::Request(request.into()), cx);
    }

    /// Take what the hub has answered since the last view.
    pub(in crate::ui) fn sync_ticket_writes(
        &mut self,
        next: &View,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(sent) = &self.tickets.writes.sent
            && let Some((outcome, lost)) = settled(&next.workspace.ticket_write, sent)
        {
            let (write, _) = self.tickets.writes.sent.take().expect("checked above");
            self.finish_ticket_write(write, outcome, lost, window, cx);
        }
        if let Some(sent) = &self.tickets.writes.launch
            && let Some((outcome, _)) = settled(&next.workspace.ticket_launch_write, sent)
        {
            let (write, _) = self.tickets.writes.launch.take().expect("checked above");
            if let Change::Move { key, status, .. } = &write.change
                && note(&outcome).is_none()
                && self.extras.merged.moved(key)
            {
                self.extras.notice = format!("{key} moved to {status}.");
            } else if let Change::Move { key, status, .. } = &write.change
                && let Some(note) = note(&outcome)
            {
                self.extras.merged.not_moved(key);
                // The session is running whatever became of the ticket.
                self.extras.notice = match outcome {
                    Outcome::Uncertain { .. } => {
                        format!("{key} may not have moved to {status}. {}", note.text)
                    }
                    _ => format!("{key} was not moved to {status}. {}", note.text),
                };
            }
        }
        self.sync_ticket_create(next, window, cx);
        self.sync_start_move(next);
    }

    fn finish_ticket_write(
        &mut self,
        write: Write,
        outcome: Outcome,
        lost: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let done = match &outcome {
            Outcome::Done { key } => Some(key.clone()),
            _ => None,
        };
        let uncertain = matches!(outcome, Outcome::Uncertain { .. });
        let (place, said) = match &write.change {
            Change::Comment { key, .. } => {
                if done.is_some() {
                    self.tickets.writes.comments.remove(key);
                }
                (Place::Comment(key.clone()), "Comment posted.".to_owned())
            }
            Change::Move { key, status, .. } => {
                if done.is_some() {
                    self.tickets.writes.moving = None;
                }
                (Place::Ticket(key.clone()), format!("Moved to {status}."))
            }
            Change::Create { project, .. } => match &done {
                Some(key) => {
                    self.ticket_created(project, key.clone(), window, cx);
                    (Place::Ticket(key.clone()), format!("Created {key}."))
                }
                None => (Place::Create, String::new()),
            },
        };
        let note = note(&outcome).unwrap_or(Note {
            text: said,
            tone: chrome::Tone::Success,
            url: None,
        });
        self.tickets.writes.note = Some((place, note));
        // The ticket as the tracker has it now, also when that is the
        // question.
        if done.is_some() || uncertain {
            if let Some(key) = self.tickets.selected.clone() {
                self.read_tickets(WorkspaceRequest::Ticket { key }, cx);
            }
            if !matches!(write.change, Change::Comment { .. }) {
                self.read_tickets(WorkspaceRequest::TicketsMine, cx);
            }
        }
        if lost {
            self.tickets.writes.lost = Some(write);
        }
        cx.notify();
    }

    fn render_ticket_note(&self, place: &Place, link: Option<String>) -> Option<Div> {
        let (at, note) = self.tickets.writes.note.as_ref()?;
        if at != place {
            return None;
        }
        let on = tickets::open_label(
            self.tracker_name(match place {
                Place::Comment(key) | Place::Ticket(key) => key,
                Place::Create => self
                    .tickets
                    .writes
                    .create
                    .as_ref()
                    .map_or("", |form| &form.project),
            }),
        );
        // An unknown result or a form only the tracker has: the way there.
        let url = (note.tone == chrome::Tone::Warning)
            .then(|| note.url.clone().or(link))
            .flatten();
        Some(
            div()
                .debug_selector(|| "ticket-write-note".into())
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().child(chrome::notice_line(
                    note.text.clone(),
                    note.tone,
                    self.palette(),
                )))
                .when_some(url, |d, url| {
                    d.child(
                        self.quiet_button("ticket-note-open", on, IconName::ExternalLink, true)
                            .debug_selector(|| "ticket-note-open".into())
                            .on_click(move |_, _, cx| cx.open_url(&url)),
                    )
                }),
        )
    }

    // ---- comments ----

    /// The comment box, or why there is none.
    pub(super) fn render_comment_box(
        &mut self,
        ticket: &Ticket,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let p = self.palette();
        let key = ticket.summary.key.clone();
        if !self.can_write_tickets() {
            let problem = self.tracker().map(|t| t.write_problem.clone());
            return problem.filter(|p| !p.is_empty()).map(|problem| {
                div()
                    .debug_selector(|| "ticket-write-problem".into())
                    .text_size(px(chrome::scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(problem)
            });
        }
        if !self.tickets.writes.comments.contains_key(&key) {
            // Boxes of other tickets stay only for the drafts in them.
            self.tickets
                .writes
                .comments
                .retain(|_, input| !input.read(cx).value().trim().is_empty());
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .auto_grow(3, 14)
                    .placeholder("Write a comment (Markdown)")
            });
            self.tickets.writes.comments.insert(key.clone(), input);
        }
        let input = &self.tickets.writes.comments[&key];
        let posting = matches!(&self.tickets.writes.sent,
            Some((write, _)) if matches!(&write.change, Change::Comment { .. }));
        let busy = self.ticket_write_busy();
        let note =
            self.render_ticket_note(&Place::Comment(key.clone()), web_url(&ticket.summary.url));
        Some(
            div()
                .debug_selector(|| "ticket-comment".into())
                .flex()
                .flex_col()
                .gap_2()
                .child(Input::new(input).small().disabled(posting))
                .children(note)
                .child(
                    div().flex().justify_end().child(
                        self.button(
                            "ticket-comment-send",
                            if posting { "Posting…" } else { "Comment" },
                            !busy,
                        )
                        .debug_selector(|| "ticket-comment-send".into())
                        .when(!busy, |d| {
                            d.on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.post_comment(key.clone(), cx)
                                }),
                            )
                        }),
                    ),
                ),
        )
    }

    fn post_comment(&mut self, key: String, cx: &mut Context<Self>) {
        let Some(input) = self.tickets.writes.comments.get(&key) else {
            return;
        };
        let body = input.read(cx).value().trim_end().to_owned();
        if body.trim().is_empty() {
            let note = Note {
                text: "Write a comment first.".into(),
                tone: chrome::Tone::Info,
                url: None,
            };
            self.tickets.writes.note = Some((Place::Comment(key), note));
            cx.notify();
            return;
        }
        self.send_ticket_write(
            Place::Comment(key.clone()),
            Change::Comment { key, body },
            cx,
        );
    }

    // ---- status ----

    /// The status, as a button that lists where the ticket can go.
    pub(super) fn render_ticket_status(
        &self,
        ticket: &Ticket,
        pill: Div,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.can_write_tickets() {
            return pill.into_any_element();
        }
        let p = self.palette();
        let enabled = !self.ticket_write_busy();
        let key = ticket.summary.key.clone();
        chrome::interactive_control(div().id("ticket-status"), p, enabled)
            .debug_selector(|| "ticket-status".into())
            .rounded_full()
            .flex()
            .items_center()
            .gap_1()
            .child(pill)
            .child(
                Icon::new(IconName::ChevronDown)
                    .size(px(icon_size::SM))
                    .text_color(rgb(p.muted)),
            )
            .when(enabled, |d| {
                d.cursor_pointer()
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        this.tickets.writes.menu = Some((key.clone(), event.position()));
                        // Asked each time: a workflow offers what fits now.
                        this.read_tickets(WorkspaceRequest::TicketMoves { key: key.clone() }, cx);
                        cx.notify();
                    }))
            })
            .into_any_element()
    }

    /// The open status menu over everything, with a backdrop that closes it.
    pub(in crate::ui) fn render_status_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (key, at) = self.tickets.writes.menu.as_ref()?;
        let p = self.palette();
        let slot = &self.view.workspace.ticket_moves;
        let mine =
            matches!(&slot.request, Some(WorkspaceRequest::TicketMoves { key: k }) if k == key);
        let line = |text: String, tone| chrome::notice_line(text, tone, p).px_2().py_1();
        let rows: Vec<AnyElement> = match mine.then(|| slot.ready_shared().cloned()).flatten() {
            Some(moves) if moves.0.is_empty() => {
                let text = format!(
                    "{} offers you no other status for this ticket.",
                    self.tracker_name(key)
                );
                vec![line(text, chrome::Tone::Info).into_any_element()]
            }
            Some(moves) => moves
                .0
                .iter()
                .enumerate()
                .map(|(ix, mv)| self.render_status_row(ix, key, mv, cx).into_any_element())
                .collect(),
            None => vec![
                match slot.failure().filter(|_| mine) {
                    Some(error) => line(error.to_owned(), chrome::Tone::Error),
                    None => line(
                        format!("Asking {}…", self.tracker_name(key)),
                        chrome::Tone::Loading,
                    ),
                }
                .into_any_element(),
            ],
        };
        let close = cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| {
            this.tickets.writes.menu = None;
            cx.notify();
        });
        let left =
            at.x.min(window.viewport_size().width - px(MENU_WIDTH + 12.))
                .max(px(12.));
        let layer = div()
            .id("ticket-status-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(gpui::MouseButton::Left, close)
            .child(
                div()
                    .id("ticket-status-menu")
                    .debug_selector(|| "ticket-status-menu".into())
                    .absolute()
                    .left(left)
                    .top(at.y + px(8.))
                    .w(px(MENU_WIDTH))
                    .max_h(px(360.))
                    .overflow_y_scroll()
                    .p_1()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .rounded(px(p.control_radius))
                    .border_1()
                    .border_color(rgb(p.border))
                    .bg(rgb(p.surface))
                    .shadow(chrome::floating_shadow(p))
                    .occlude()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .children(rows),
            );
        Some(gpui::deferred(layer).with_priority(2).into_any_element())
    }

    fn render_status_row(
        &self,
        ix: usize,
        key: &str,
        mv: &Move,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette();
        let selector = format!("ticket-move-{}", mv.id);
        // The transition's own name says more only when it differs.
        let named = (!mv.name.is_empty() && !mv.name.eq_ignore_ascii_case(&mv.status))
            .then(|| mv.name.clone());
        let detail = match (named, mv.asks()) {
            (Some(name), true) => Some(format!("{name} · asks for more")),
            (Some(name), false) => Some(name),
            (None, true) => Some("Asks for more".into()),
            (None, false) => None,
        };
        let (key, mv) = (key.to_owned(), mv.clone());
        let status = if mv.status.is_empty() {
            mv.name.clone()
        } else {
            mv.status.clone()
        };
        chrome::interactive_control(div().id(("ticket-move", ix)), p, true)
            .debug_selector(move || selector.clone())
            .px_2()
            .py_1()
            .rounded(px(p.control_radius))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(p.selected)))
            .flex()
            .flex_col()
            .child(
                div()
                    .text_size(px(chrome::scale::BODY))
                    .text_color(rgb(super::tickets::category_color(mv.category, p)))
                    .child(status),
            )
            .when_some(detail, |d, detail| {
                d.child(
                    div()
                        .text_size(px(chrome::scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child(detail),
                )
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.choose_move(key.clone(), mv.clone(), window, cx)
            }))
    }

    fn choose_move(&mut self, key: String, mv: Move, window: &mut Window, cx: &mut Context<Self>) {
        self.tickets.writes.menu = None;
        self.tickets.writes.moving = None;
        self.tickets.writes.note = None;
        cx.notify();
        let missing = ticket_writes::unsupported(&mv.fields);
        if !missing.is_empty() {
            let text = format!(
                "Moving {key} to {} needs {}, which only {}'s own form can fill in.",
                mv.status,
                missing.join(", "),
                self.tracker_name(&key)
            );
            let note = Note {
                text,
                tone: chrome::Tone::Warning,
                url: None,
            };
            self.tickets.writes.note = Some((Place::Ticket(key), note));
        } else if mv.asks() {
            let fields = shown(&mv.fields, false)
                .cloned()
                .map(|field| FieldUi::new(field, window, cx))
                .collect();
            self.tickets.writes.moving = Some(MoveUi { key, mv, fields });
        } else {
            self.send_move(key, &mv, Answers::new(), cx);
        }
    }

    fn send_move(&mut self, key: String, mv: &Move, fields: Answers, cx: &mut Context<Self>) {
        let change = Change::Move {
            key: key.clone(),
            id: mv.id.clone(),
            status: mv.status.clone(),
            fields,
        };
        self.send_ticket_write(Place::Ticket(key), change, cx);
    }

    /// Under the ticket's header: a move being made, the answers one needs,
    /// or what came of the last.
    pub(super) fn render_ticket_move(
        &self,
        ticket: &Ticket,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let p = self.palette();
        let key = &ticket.summary.key;
        let sending = match &self.tickets.writes.sent {
            Some((write, _)) => match &write.change {
                Change::Move { key: k, status, .. } if k == key => Some(status.clone()),
                _ => None,
            },
            None => None,
        };
        let note =
            self.render_ticket_note(&Place::Ticket(key.clone()), web_url(&ticket.summary.url));
        let form = self
            .tickets
            .writes
            .moving
            .as_ref()
            .filter(|m| m.key == *key && self.can_write_tickets());
        if sending.is_none() && note.is_none() && form.is_none() {
            return None;
        }
        let busy = self.ticket_write_busy();
        let progress = sending.map(|status| {
            chrome::notice_line(format!("Moving to {status}…"), chrome::Tone::Loading, p)
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .children(form.map(|form| {
                    chrome::card(p)
                        .debug_selector(|| "ticket-move-form".into())
                        .p_4()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .text_size(px(chrome::scale::HEADING))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("Move to {}", form.mv.status)),
                        )
                        .children(self.render_ticket_fields(&form.fields, Form::Move, busy, cx))
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    self.button("ticket-move-cancel", "Cancel", !busy)
                                        .debug_selector(|| "ticket-move-cancel".into())
                                        .when(!busy, |d| {
                                            d.on_click(cx.listener(|this, _, _, cx| {
                                                this.tickets.writes.moving = None;
                                                cx.notify();
                                            }))
                                        }),
                                )
                                .child(
                                    self.button("ticket-move-send", "Move", !busy)
                                        .debug_selector(|| "ticket-move-send".into())
                                        .when(!busy, |d| {
                                            d.on_click(cx.listener(|this, _, _, cx| {
                                                let Some(form) = &this.tickets.writes.moving else {
                                                    return;
                                                };
                                                let fields = answers(&form.fields, cx);
                                                let (key, mv) = (form.key.clone(), form.mv.clone());
                                                this.send_move(key, &mv, fields, cx);
                                            }))
                                        }),
                                ),
                        )
                }))
                .children(progress)
                .children(note),
        )
    }

    // ---- fields ----

    pub(super) fn render_ticket_fields(
        &self,
        fields: &[FieldUi],
        form: Form,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        fields
            .iter()
            .enumerate()
            .map(|(ix, field)| {
                let input = match &field.control {
                    Control::Text(input) => {
                        Input::new(input).small().disabled(busy).into_any_element()
                    }
                    Control::Select(picker) => Select::new(picker)
                        .disabled(busy)
                        .placeholder("Choose…")
                        .into_any_element(),
                    Control::Me(_) if field.field.required => div()
                        .text_size(px(chrome::scale::BODY))
                        .child("You")
                        .into_any_element(),
                    Control::Me(on) => Switch::new(("ticket-field-me", ix))
                        .checked(*on)
                        .disabled(busy)
                        .on_click(cx.listener(move |this, on: &bool, _, cx| {
                            let page = &mut this.tickets;
                            let fields = match form {
                                Form::Move => page.writes.moving.as_mut().map(|m| &mut m.fields),
                                Form::Create => page.writes.create.as_mut().map(|c| &mut c.fields),
                                Form::Proposal => page.proposals.fields(),
                            };
                            if let Some(field) = fields.and_then(|f| f.get_mut(ix)) {
                                field.control = Control::Me(*on);
                            }
                            cx.notify();
                        }))
                        .into_any_element(),
                };
                let label = if field.field.id == "assignee" && !field.field.required {
                    "Assign to me".to_owned()
                } else {
                    field.field.name.clone()
                };
                self.ticket_field(label, format!("ticket-field-{}", field.field.id), input)
            })
            .collect()
    }

    pub(super) fn ticket_field(
        &self,
        label: impl Into<SharedString>,
        selector: String,
        input: impl IntoElement,
    ) -> Div {
        let p = self.palette();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_size(px(chrome::scale::META))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(p.muted))
                    .child(label.into()),
            )
            .child(div().debug_selector(move || selector.clone()).child(input))
    }

    // ---- new ticket ----

    pub(super) fn ticket_form_open(&self) -> bool {
        self.can_write_tickets() && self.tickets.writes.create.as_ref().is_some_and(|c| c.open)
    }

    /// The Tickets page with the New ticket form, from anywhere.
    pub(in crate::ui) fn new_ticket(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ask_window(window, cx, move |this, window, cx| {
            this.new_ticket(window, cx)
        }) {
            return;
        }
        if !self.can_write_tickets() {
            return;
        }
        self.open_feature(Screen::Tickets, window, cx);
        if self.screen != Screen::Tickets {
            return;
        }
        if self.tickets.writes.create.is_none() {
            let form = self.create_ui(window, cx);
            self.tickets.writes.create = Some(form);
        }
        if self.view.workspace.ticket_projects.ready().is_none() {
            let query = String::new();
            self.read_tickets(WorkspaceRequest::TicketProjects { query }, cx);
        }
        let form = self.tickets.writes.create.as_mut().expect("made above");
        form.open = true;
        let (project, title) = (form.project.clone(), form.title.clone());
        let typed = !form.issue_type.is_empty();
        if !project.is_empty() && !typed {
            self.read_tickets(WorkspaceRequest::TicketTypes { project }, cx);
        }
        title.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn create_ui(&self, window: &mut Window, cx: &mut Context<Self>) -> CreateUi {
        // Where the last one went, else the first project of the settings.
        let project = self
            .settings
            .ticket_create_project
            .get(&self.project_scope)
            .cloned()
            .or_else(|| self.tracker()?.projects.first().cloned())
            .unwrap_or_default();
        let known = (!project.is_empty()).then(|| (project.clone(), project.clone()));
        let projects = picker("ticket-project", known, window, cx);
        projects.update(cx, |picker, cx| {
            picker.set_selected_value(&project, window, cx)
        });
        let types = picker("ticket-type", None, window, cx);
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Find another project"));
        let _watch = [
            cx.subscribe_in(
                &projects,
                window,
                |this, _, event: &SelectEvent<SearchableVec<PickerItem>>, _, cx| {
                    let SelectEvent::Confirm(Some(project)) = event else {
                        return;
                    };
                    this.choose_ticket_project(project.clone(), cx);
                },
            ),
            cx.subscribe_in(
                &types,
                window,
                |this, _, event: &SelectEvent<SearchableVec<PickerItem>>, _, cx| {
                    let SelectEvent::Confirm(Some(issue_type)) = event else {
                        return;
                    };
                    this.choose_ticket_type(issue_type.clone(), cx);
                },
            ),
            cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.search_ticket_projects(cx);
                }
            }),
        ];
        CreateUi {
            open: false,
            project,
            issue_type: String::new(),
            projects,
            types,
            search,
            searching: None,
            title: cx.new(|cx| InputState::new(window, cx).placeholder("A short summary")),
            parent: cx.new(|cx| InputState::new(window, cx).placeholder("PROJ-123")),
            description: cx.new(|cx| {
                InputState::new(window, cx)
                    .auto_grow(6, 16)
                    .placeholder("Description (Markdown)")
            }),
            fields: Vec::new(),
            seen: (0, 0, 0),
            _watch,
        }
    }

    fn search_ticket_projects(&mut self, cx: &mut Context<Self>) {
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                let Some(form) = &this.tickets.writes.create else {
                    return;
                };
                let query = form.search.read(cx).value().trim().to_owned();
                this.read_tickets(WorkspaceRequest::TicketProjects { query }, cx);
            });
        });
        if let Some(form) = &mut self.tickets.writes.create {
            form.searching = Some(task);
        }
    }

    fn choose_ticket_project(&mut self, project: String, cx: &mut Context<Self>) {
        let Some(form) = &mut self.tickets.writes.create else {
            return;
        };
        if form.project == project {
            return;
        }
        // The type's id belongs to the old project; its name may be in both.
        form.project = project.clone();
        form.issue_type.clear();
        self.read_tickets(WorkspaceRequest::TicketTypes { project }, cx);
        cx.notify();
    }

    fn choose_ticket_type(&mut self, issue_type: String, cx: &mut Context<Self>) {
        let Some(form) = &mut self.tickets.writes.create else {
            return;
        };
        form.issue_type = issue_type.clone();
        let project = form.project.clone();
        self.read_tickets(
            WorkspaceRequest::TicketForm {
                project,
                issue_type,
            },
            cx,
        );
        cx.notify();
    }

    fn sync_ticket_create(&mut self, next: &View, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.tickets.writes.create else {
            return;
        };
        let slot = &next.workspace.ticket_projects;
        if slot.number > form.seen.0
            && let Some(projects) = slot.ready()
        {
            form.seen.0 = slot.number;
            let mut options: Vec<(String, String)> = projects
                .projects
                .iter()
                .map(|p| (p.id.clone(), format!("{} ({})", p.name, p.id)))
                .collect();
            if !form.project.is_empty() && !options.iter().any(|(id, _)| *id == form.project) {
                options.insert(0, (form.project.clone(), form.project.clone()));
            }
            fill_picker(
                &form.projects,
                "ticket-project",
                options,
                &form.project,
                window,
                cx,
            );
        }
        let mut choose = None;
        let slot = &next.workspace.ticket_types;
        let asked = matches!(&slot.request,
            Some(WorkspaceRequest::TicketTypes { project }) if *project == form.project);
        if asked
            && slot.number > form.seen.1
            && let Some(types) = slot.ready()
        {
            form.seen.1 = slot.number;
            let options = &types.0;
            // The first full ticket the project lists, "Task" before others.
            let first = options
                .iter()
                .find(|t| !t.subtask && t.name.eq_ignore_ascii_case("task"))
                .or_else(|| options.iter().find(|t| !t.subtask))
                .or(options.first());
            let kept = options.iter().find(|t| t.id == form.issue_type);
            let chosen = kept.or(first).map(|t| t.id.clone()).unwrap_or_default();
            fill_picker(
                &form.types,
                "ticket-type",
                options
                    .iter()
                    .map(|t| (t.id.clone(), t.name.clone()))
                    .collect(),
                &chosen,
                window,
                cx,
            );
            choose = (!chosen.is_empty()).then_some(chosen);
        }
        let slot = &next.workspace.ticket_form;
        let asked = matches!(&slot.request,
            Some(WorkspaceRequest::TicketForm { project, issue_type })
                if *project == form.project && *issue_type == form.issue_type);
        if asked
            && slot.number > form.seen.2
            && let Some(answer) = slot.ready()
        {
            form.seen.2 = slot.number;
            // An answer already given to the same question stays.
            let mut old = std::mem::take(&mut form.fields);
            form.fields = shown(&answer.fields, true)
                .map(|field| match old.iter().position(|f| f.field == *field) {
                    Some(ix) => old.swap_remove(ix),
                    None => FieldUi::new(field.clone(), window, cx),
                })
                .collect();
        }
        if let Some(chosen) = choose {
            self.choose_ticket_type(chosen, cx);
        }
    }

    /// The tracker made the ticket: the draft is done with, and the page
    /// shows what became of it.
    fn ticket_created(
        &mut self,
        project: &str,
        key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings
            .ticket_create_project
            .insert(self.project_scope.clone(), project.to_owned());
        self.save_settings(cx);
        if let Some(form) = &mut self.tickets.writes.create {
            form.open = false;
            for input in [&form.title, &form.parent, &form.description] {
                input.update(cx, |input, cx| input.set_value("", window, cx));
            }
            let fields = form.fields.iter().map(|f| f.field.clone());
            form.fields = fields
                .collect::<Vec<_>>()
                .into_iter()
                .map(|field| FieldUi::new(field, window, cx))
                .collect();
        }
        self.tickets.back.clear();
        self.tickets.preview = None;
        self.tickets.selected = Some(key);
    }

    fn submit_ticket(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.tickets.writes.create else {
            return;
        };
        let title = form.title.read(cx).value().trim().to_owned();
        if title.is_empty() {
            let note = Note {
                text: "Write a title first.".into(),
                tone: chrome::Tone::Info,
                url: None,
            };
            self.tickets.writes.note = Some((Place::Create, note));
            cx.notify();
            return;
        }
        let Some(takes) = self.create_form() else {
            return;
        };
        let read = |input: &Entity<InputState>, takes| {
            let text = input.read(cx).value().trim().to_owned();
            (takes != Presence::Absent && !text.is_empty()).then_some(text)
        };
        let change = Change::Create {
            project: form.project.clone(),
            issue_type: form.issue_type.clone(),
            title,
            description: read(&form.description, takes.description).unwrap_or_default(),
            parent: read(&form.parent, takes.parent),
            fields: answers(&form.fields, cx),
        };
        self.send_ticket_write(Place::Create, change, cx);
    }

    /// What the chosen project and type take, once the tracker said.
    fn create_form(&self) -> Option<&ticket_writes::CreateForm> {
        let form = self.tickets.writes.create.as_ref()?;
        let slot = &self.view.workspace.ticket_form;
        matches!(&slot.request,
            Some(WorkspaceRequest::TicketForm { project, issue_type })
                if *project == form.project && *issue_type == form.issue_type)
        .then(|| slot.ready())
        .flatten()
    }

    /// "New ticket", beside the page's Refresh.
    pub(super) fn render_new_ticket_button(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        if !self.can_write_tickets() || self.ticket_form_open() {
            return None;
        }
        Some(
            self.button("ticket-new", "New ticket", true)
                .debug_selector(|| "ticket-new".into())
                .on_click(cx.listener(|this, _, window, cx| this.new_ticket(window, cx))),
        )
    }

    pub(super) fn render_ticket_create(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let Some(form) = &self.tickets.writes.create else {
            return div();
        };
        let on = self.tracker_name(&form.project);
        let creating = matches!(&self.tickets.writes.sent,
            Some((write, _)) if matches!(write.change, Change::Create { .. }));
        let busy = self.ticket_write_busy();
        let takes = self.create_form();
        let missing = takes
            .map(|t| ticket_writes::unsupported(&t.fields))
            .unwrap_or_default();
        let projects = &self.view.workspace.ticket_projects;
        let searchable = projects.value.as_ref().is_some_and(|p| p.truncated)
            || !form.search.read(cx).value().is_empty();
        // What is being read, or why it could not be.
        let slots = [
            (projects.is_loading(), projects.failure(), "projects"),
            (
                self.view.workspace.ticket_types.is_loading(),
                self.view.workspace.ticket_types.failure(),
                "ticket types",
            ),
            (
                self.view.workspace.ticket_form.is_loading(),
                self.view.workspace.ticket_form.failure(),
                "fields",
            ),
        ];
        let reading = slots.iter().find_map(|(loading, error, what)| {
            if let Some(error) = error {
                Some(chrome::notice_line(
                    (*error).to_owned(),
                    chrome::Tone::Error,
                    p,
                ))
            } else {
                loading.then(|| {
                    chrome::notice_line(
                        format!("Reading the {what} from {on}…"),
                        chrome::Tone::Loading,
                        p,
                    )
                })
            }
        });
        let ready = takes.is_some() && missing.is_empty() && !busy;
        let blocked = takes.filter(|_| !missing.is_empty()).map(|takes| {
            let url = web_url(&takes.url);
            div()
                .debug_selector(|| "ticket-create-blocked".into())
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().child(chrome::notice_line(
                    format!(
                        "This type needs {}, which only {on}'s own form can fill in.",
                        missing.join(", ")
                    ),
                    chrome::Tone::Warning,
                    p,
                )))
                .when_some(url, |d, url| {
                    d.child(
                        self.quiet_button(
                            "ticket-create-open",
                            tickets::open_label(on),
                            IconName::ExternalLink,
                            true,
                        )
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                    )
                })
        });
        let takes_parent = takes.map(|t| t.parent).unwrap_or_default();
        // Shown until the tracker says the type has none, so typing can start.
        let takes_description = takes.is_none_or(|t| t.description != Presence::Absent);
        chrome::card(p)
            .debug_selector(|| "ticket-create".into())
            .p_4()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .text_size(px(chrome::scale::SUBTITLE))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("New ticket"),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_4()
                    .child(
                        self.ticket_field(
                            "Project",
                            "ticket-create-project".into(),
                            Select::new(&form.projects)
                                .disabled(creating)
                                .placeholder("Choose a project")
                                .search_placeholder("Find a project…"),
                        )
                        .flex_1()
                        .min_w(px(220.)),
                    )
                    .child(
                        self.ticket_field(
                            "Type",
                            "ticket-create-type".into(),
                            Select::new(&form.types)
                                .disabled(creating || form.project.is_empty())
                                .placeholder("Choose a type"),
                        )
                        .flex_1()
                        .min_w(px(180.)),
                    ),
            )
            .when(searchable, |d| {
                d.child(self.ticket_field(
                    "There are more projects than the list shows",
                    "ticket-create-search".into(),
                    Input::new(&form.search).small().disabled(creating),
                ))
            })
            .child(self.ticket_field(
                "Title",
                "ticket-create-title".into(),
                Input::new(&form.title).small().disabled(creating),
            ))
            .when(takes_parent != Presence::Absent, |d| {
                d.child(self.ticket_field(
                    if takes_parent == Presence::Required {
                        "Parent"
                    } else {
                        "Parent (optional)"
                    },
                    "ticket-create-parent".into(),
                    Input::new(&form.parent).small().disabled(creating),
                ))
            })
            .when(takes_description, |d| {
                d.child(self.ticket_field(
                    "Description",
                    "ticket-create-description".into(),
                    Input::new(&form.description).small().disabled(creating),
                ))
            })
            .children(self.render_ticket_fields(&form.fields, Form::Create, creating, cx))
            .children(reading)
            .children(blocked)
            .children(
                self.render_ticket_note(
                    &Place::Create,
                    takes.and_then(|takes| web_url(&takes.url)),
                ),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        self.button("ticket-create-cancel", "Cancel", !creating)
                            .debug_selector(|| "ticket-create-cancel".into())
                            .when(!creating, |d| {
                                d.on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(form) = &mut this.tickets.writes.create {
                                        form.open = false;
                                    }
                                    cx.notify();
                                }))
                            }),
                    )
                    .child(
                        self.primary_button(
                            "ticket-create-send",
                            if creating {
                                "Creating…"
                            } else {
                                "Create ticket"
                            },
                            ready,
                        )
                        .debug_selector(|| "ticket-create-send".into())
                        .when(ready, |d| {
                            d.on_click(cx.listener(|this, _, _, cx| this.submit_ticket(cx)))
                        }),
                    ),
            )
    }

    // ---- start work ----

    /// Ask for the moves "Start work" may offer.
    pub(in crate::ui) fn read_start_moves(&mut self, key: String, cx: &mut Context<Self>) {
        if self.can_write_tickets() {
            self.read_tickets(WorkspaceRequest::TicketMoves { key }, cx);
        }
    }

    /// The session started: move its ticket. Whatever comes of it, the
    /// session runs.
    pub(in crate::ui) fn move_started_ticket(
        &mut self,
        key: String,
        mv: &Move,
        cx: &mut Context<Self>,
    ) {
        let after = self.view.workspace.ticket_launch_write.number;
        let write = request_id()
            .filter(|_| self.tickets.writes.launch.is_none())
            .map(|request_id| Write {
                request_id,
                change: Change::Move {
                    key: key.clone(),
                    id: mv.id.clone(),
                    status: mv.status.clone(),
                    fields: Answers::new(),
                },
                launch: true,
            });
        let sent = write.filter(|write| {
            let request = WorkspaceRequest::TicketWrite(Box::new(write.clone()));
            self.controller
                .command(Command::Request(request.into()))
                .is_ok()
        });
        match sent {
            Some(write) => self.tickets.writes.launch = Some((write, after)),
            None => {
                self.extras.notice = format!("{key} was not moved to {}.", mv.status);
            }
        }
        cx.notify();
    }
}
