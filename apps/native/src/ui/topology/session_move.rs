//! "Continue on another machine": the dialog that starts moving a session to
//! or from a linked machine, how a move is getting on, and what the two
//! sessions say of each other afterwards. The model is
//! `wks_native::topology::session_move`; the hub does the move, and this only
//! asks for it and reads how it stands, so closing any of it loses nothing.
use super::*;
use gpui::{AnyElement, FontWeight, deferred, relative};
use gpui_component::{
    Disableable as _,
    scroll::{Scrollbar, ScrollbarShow},
    switch::Switch,
};
use wks_native::kernel::{SessionId, methods};
use wks_native::requests::TopologyRequest;
use wks_native::topology::federation as fed;
use wks_native::topology::session_move::{
    self as moving, Act, Ask, Brief, Checked, Left, Move, Offer, State,
};

/// How long a finished move is still told of beside its session's chat, when
/// there is more to say than where it went.
const TOLD_FOR_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Default)]
pub(in crate::ui) struct MoveUi {
    dialog: Option<Dialog>,
    /// What has the keyboard while the dialog is open.
    pub(in crate::ui) focus: Option<gpui::FocusHandle>,
    /// Finished moves whose card was put away in this chat.
    dismissed: std::collections::BTreeSet<String>,
    scroll: gpui::ScrollHandle,
}

#[cfg(test)]
impl MoveUi {
    pub(in crate::ui) fn more_than_fits(&self) -> bool {
        self.scroll.max_offset().height > px(0.)
    }

    pub(in crate::ui) fn full_access(&self) -> Option<bool> {
        match self.dialog.as_ref()? {
            Dialog::Choose(choice) => Some(choice.ask.full_access),
            Dialog::Follow(_) => None,
        }
    }
}

enum Dialog {
    Choose(Choice),
    /// The move with this id.
    Follow(String),
}

/// What the dialog is about to ask for.
struct Choice {
    ask: Ask,
    /// The answer for another brief, on screen until the one for this comes.
    /// The brief changes only its notes, and nothing is started from it.
    before: Option<Box<Checked>>,
    /// The check made for `ask` as it stands; its answer has a number past
    /// this one.
    checked_after: Option<u64>,
    /// The connection it was made on.
    connection: u64,
    /// The start sent: past which number its answer is, and what it asks.
    started: Option<(u64, Ask)>,
    /// Why the hub did not start it.
    refused: String,
}

impl Choice {
    /// Both ends are known.
    fn complete(&self) -> bool {
        self.ask.to.is_some() || fed::host_of(self.ask.session.as_str()).is_some()
    }
}

/// What the hub said of the choice on screen.
enum Check<'a> {
    /// No machine is picked yet.
    Unasked,
    Asking,
    Refused(&'a str),
    Ready(&'a Checked),
}

impl Workspace {
    fn may_move(&self) -> bool {
        self.view.shell.connected
            && !self.demo
            && self.view.may_call(methods::SESSIONS_MOVE_CHECK)
            && self.view.may_call(methods::SESSIONS_MOVE)
    }

    /// Whether, and which way, `session` can be offered to go on.
    pub(in crate::ui) fn move_offer(&self, session: &Session) -> Option<Offer> {
        self.may_move()
            .then(|| moving::offer(session, &self.view.topology))
            .flatten()
    }

    fn rostered(&self, id: &str) -> Option<&Session> {
        self.view.sessions.roster.iter().find(|s| s.id == id)
    }

    /// The offer for the session on screen, for the command palette.
    pub(in crate::ui) fn move_offer_here(&self) -> Option<Offer> {
        self.move_offer(self.rostered(self.session_on_screen()?)?)
    }

    pub(in crate::ui) fn continue_session_here(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.session_on_screen().map(SessionId::from) {
            self.start_moving(id, window, cx);
        }
    }

    /// Open the dialog for `session`.
    pub(in crate::ui) fn start_moving(
        &mut self,
        session: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let offer = self
            .rostered(session.as_str())
            .and_then(|s| self.move_offer(s));
        let Some(offer) = offer else {
            return;
        };
        // With one machine to go to there is nothing to pick.
        let usable: Vec<_> = moving::machines(&self.view.topology)
            .into_iter()
            .filter(|m| m.not_now().is_none())
            .collect();
        let to = match (offer, usable.as_slice()) {
            (Offer::There, [only]) => Some(only.name.clone()),
            _ => None,
        };
        self.linked.moving.dialog = Some(Dialog::Choose(Choice {
            ask: Ask::new(session, to),
            before: None,
            checked_after: None,
            connection: 0,
            started: None,
            refused: String::new(),
        }));
        self.linked.moving.scroll = Default::default();
        // Which machines take work from here may have changed since.
        if offer == Offer::There {
            self.command(Command::Request(TopologyRequest::PeerConfig.into()), cx);
        }
        self.check_move(cx);
        self.hold_move_focus(window, cx);
        cx.notify();
    }

    fn follow_move(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let asked = id.clone();
        if self.ask_window(window, cx, move |this, window, cx| {
            this.follow_move(asked, window, cx)
        }) {
            return;
        }
        self.linked.moving.dialog = Some(Dialog::Follow(id));
        self.linked.moving.scroll = Default::default();
        self.hold_move_focus(window, cx);
        cx.notify();
    }

    /// Escape, Cancel or a press outside. `false` when it was not open.
    pub(in crate::ui) fn close_moving(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.linked.moving.dialog.take().is_some();
        if open {
            cx.notify();
        }
        open
    }

    pub(in crate::ui) fn moving_open(&self) -> bool {
        self.linked.moving.dialog.is_some()
    }

    /// The keyboard stays in the dialog while it is open, also when what had
    /// it is gone from the dialog, and goes back to the window afterwards.
    pub(in crate::ui) fn hold_move_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // What asks before the window closes is above it.
        let above = self.extras.closing.asking.is_some();
        let moving = &mut self.linked.moving;
        if moving.dialog.is_none() {
            if let Some(focus) = moving.focus.take()
                && focus.contains_focused(window, cx)
            {
                window.focus(&self.focus);
            }
            return;
        }
        let focus = moving.focus.get_or_insert_with(|| cx.focus_handle());
        if !above && !focus.is_focused(window) && !focus.contains_focused(window, cx) {
            window.focus(focus);
        }
    }

    /// Ask the hub about the choice as it now stands.
    fn check_move(&mut self, cx: &mut Context<Self>) {
        let after = self.view.topology.move_check.number;
        let connection = self.view.shell.connection;
        let connected = self.view.shell.connected;
        let Some(Dialog::Choose(choice)) = &mut self.linked.moving.dialog else {
            return;
        };
        choice.refused.clear();
        choice.checked_after = None;
        if !choice.complete() || !connected {
            return;
        }
        choice.checked_after = Some(after);
        choice.connection = connection;
        let ask = choice.ask.checked_as();
        self.command(Command::Request(TopologyRequest::MoveCheck(ask).into()), cx);
        cx.notify();
    }

    /// The answer for the choice on screen, never one for a choice, or an
    /// opening of the dialog, before it.
    fn move_checked(&self, choice: &Choice) -> Check<'_> {
        let Some(after) = choice.checked_after else {
            return Check::Unasked;
        };
        let slot = &self.view.topology.move_check;
        let ours = slot.number > after
            && matches!(&slot.request, Some(TopologyRequest::MoveCheck(ask))
                if *ask == choice.ask.checked_as());
        if !ours || slot.is_loading() {
            return Check::Asking;
        }
        match (slot.failure(), slot.ready()) {
            (Some(why), _) => Check::Refused(why),
            (None, Some(checked)) => Check::Ready(checked),
            (None, None) => Check::Refused("The hub's answer could not be read."),
        }
    }

    fn begin_move(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Choose(choice)) = &self.linked.moving.dialog else {
            return;
        };
        let Check::Ready(checked) = self.move_checked(choice) else {
            return;
        };
        if choice.started.is_some()
            || self.view.topology.move_start.is_loading()
            || (checked.project.is_none() && choice.ask.project.is_none())
        {
            return;
        }
        let mut ask = choice.ask.clone();
        ask.full_access &= checked.full_access_now;
        let after = self.view.topology.move_start.number;
        if let Some(Dialog::Choose(choice)) = &mut self.linked.moving.dialog {
            choice.started = Some((after, ask.clone()));
            choice.refused.clear();
        }
        self.command(Command::Request(TopologyRequest::MoveStart(ask).into()), cx);
        cx.notify();
    }

    fn pick_brief(&mut self, brief: Brief, cx: &mut Context<Self>) {
        let Some(Dialog::Choose(choice)) = &self.linked.moving.dialog else {
            return;
        };
        if choice.started.is_some() || choice.ask.brief == brief {
            return;
        }
        let before = match self.move_checked(choice) {
            Check::Ready(checked) => Some(Box::new(checked.clone())),
            _ => None,
        };
        if let Some(Dialog::Choose(choice)) = &mut self.linked.moving.dialog {
            choice.ask.brief = brief;
            choice.before = before.or(choice.before.take());
        }
        self.check_move(cx);
    }

    fn act_on_move(&mut self, id: String, act: Act, cx: &mut Context<Self>) {
        self.command(
            Command::Request(TopologyRequest::MoveAct { id, act }.into()),
            cx,
        );
    }

    /// A new view: a start that settled, a move that is now listed, a
    /// connection the check on screen was not made on.
    pub(in crate::ui) fn sync_moving(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Choose(choice)) = &self.linked.moving.dialog else {
            return;
        };
        let topology = &self.view.topology;
        let session = choice.ask.session.as_str();
        if self.view.shell.connected && self.rostered(session).is_none() {
            self.linked.moving.dialog = None;
            return;
        }
        // Begun, here or by another client: also when the answer that says
        // so was lost.
        let open = topology.moves().and_then(|moves| moves.open(session));
        let start = &topology.move_start;
        let sent = choice.started.as_ref();
        let ours = sent.is_some_and(|(after, ask)| {
            start.number > *after
                && matches!(&start.request, Some(TopologyRequest::MoveStart(of)) if of == ask)
        });
        let begun = start.ready().filter(|_| ours).map(|begun| &begun.id);
        if let Some(id) = open.map(|m| &m.id).or(begun) {
            self.linked.moving.dialog = Some(Dialog::Follow(id.clone()));
            return;
        }
        let lost = choice.connection != self.view.shell.connection;
        let why = match sent {
            None => None,
            Some(_) if start.is_loading() => None,
            Some(_) if ours => Some(start.failure().unwrap_or("The move did not start.")),
            // Another start was still out when it was sent, or the connection
            // was gone: it never left this client.
            Some((after, _)) if start.number > *after || lost => {
                Some("The move was not sent. Try again.")
            }
            Some(_) => None,
        };
        let why = why.map(str::to_owned);
        let again = choice.complete()
            && choice.started.is_none()
            && self.view.shell.connected
            && (choice.checked_after.is_none() || choice.connection != self.view.shell.connection);
        if let (Some(why), Some(Dialog::Choose(choice))) = (why, &mut self.linked.moving.dialog) {
            choice.started = None;
            choice.refused = why;
        } else if again {
            if let Some(Dialog::Choose(choice)) = &mut self.linked.moving.dialog {
                choice.before = None;
            }
            self.check_move(cx);
        }
    }

    fn open_moved(&mut self, session: SessionId, window: &mut Window, cx: &mut Context<Self>) {
        let asked = session.clone();
        if self.ask_window(window, cx, move |this, window, cx| {
            this.open_moved(asked, window, cx)
        }) {
            return;
        }
        self.close_moving(cx);
        self.show_screen(Screen::Conversation, window, cx);
        self.go_to_session(session, window, cx);
    }

    /// "Open" for the session at the other end; off until it is listed.
    fn open_moved_button(
        &self,
        id: &'static str,
        label: &'static str,
        session: SessionId,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let listed = self.rostered(session.as_str()).is_some();
        self.button(id, label, listed)
            .debug_selector(move || id.into())
            .when(listed, |d| {
                d.on_click(cx.listener(move |this, _, window, cx| {
                    this.open_moved(session.clone(), window, cx)
                }))
            })
    }

    /// Where the move is, and why it stopped.
    fn move_status(&self, m: &Move) -> Div {
        let p = self.palette();
        let tone = match m.state {
            State::Stopped => chrome::Tone::Warning,
            State::Done => chrome::Tone::Success,
            State::Cancelled => chrome::Tone::Info,
            _ => chrome::Tone::Loading,
        };
        let failed = self.act_failure(m).map(str::to_owned);
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                chrome::notice_line(m.headline(), tone, p).debug_selector(|| "move-status".into()),
            )
            .children(m.progress().map(|(part, label)| {
                div()
                    .debug_selector(|| "move-progress".into())
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_3()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h(px(4.))
                            .rounded(px(radius::HAIRLINE))
                            .bg(chrome::tonal(p, alpha::HOVER))
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(part.clamp(0., 1.)))
                                    .rounded(px(radius::HAIRLINE))
                                    .bg(rgb(p.accent)),
                            ),
                    )
                    .child(div().flex_shrink_0().child(label))
            }))
            .when(!m.why.is_empty() && (m.stopped() || m.over()), |d| {
                d.child(
                    div()
                        .debug_selector(|| "move-why".into())
                        .text_size(px(scale::META))
                        .text_color(rgb(p.text))
                        .child(m.why.clone()),
                )
            })
            .children(failed.map(|why| {
                chrome::notice_line(why, chrome::Tone::Error, p)
                    .debug_selector(|| "move-act-error".into())
            }))
            .children(self.moves_unread().filter(|_| !m.over()).map(|why| {
                chrome::notice_line(
                    format!("This may be out of date. {why}"),
                    chrome::Tone::Warning,
                    p,
                )
                .debug_selector(|| "move-list-error".into())
            }))
    }

    /// Why the hub's list could not be read just now; it is asked again.
    fn moves_unread(&self) -> Option<String> {
        let why = self.view.topology.moves_failure()?;
        Some(format!("How the move stands could not be read: {why}"))
    }

    /// Why this move could not be gone on with or cancelled just now.
    fn act_failure(&self, m: &Move) -> Option<&str> {
        let slot = &self.view.topology.move_act;
        match &slot.request {
            Some(TopologyRequest::MoveAct { id, .. }) if *id == m.id && !m.over() => slot.failure(),
            _ => None,
        }
    }

    /// The buttons of a move, `others` among them: Continue while it is stopped,
    /// Open when it is done. Cancel is apart from them at the other end, so
    /// that no button takes the place of one that was just pressed and is gone.
    /// Ids are the caller's, since both places can be on screen at once.
    fn move_buttons(
        &self,
        m: &Move,
        [cancel, resume, open]: [&'static str; 3],
        others: Vec<Stateful<Div>>,
        cx: &mut Context<Self>,
    ) -> Div {
        let busy = self.view.topology.move_act.is_loading();
        let can =
            |method| self.view.shell.connected && !self.demo && !busy && self.view.may_call(method);
        let mut buttons = others;
        let cancel = m.cancellable().then(|| {
            let can = can(methods::SESSIONS_MOVE_CANCEL);
            let id = m.id.clone();
            self.button(cancel, "Cancel the move", can)
                .debug_selector(move || cancel.into())
                .when(can, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        this.act_on_move(id.clone(), Act::Cancel, cx);
                    }))
                })
        });
        if m.stopped() {
            let can = can(methods::SESSIONS_MOVE_RESUME);
            let id = m.id.clone();
            buttons.push(
                self.primary_button(resume, "Continue", can)
                    .debug_selector(move || resume.into())
                    .when(can, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            this.act_on_move(id.clone(), Act::Resume, cx);
                        }))
                    }),
            );
        }
        if let (State::Done, Some(session)) = (m.state, &m.new_session) {
            buttons.push(self.open_moved_button(open, "Open", session.clone(), cx));
        }
        div()
            .w_full()
            .flex()
            .flex_wrap()
            .justify_between()
            .gap_2()
            .child(div().children(cancel))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .children(buttons),
            )
    }

    /// Beside the chat of a session that is moved, or was: how that goes, and
    /// afterwards where its work went on.
    pub(in crate::ui) fn render_move_card(
        &self,
        session: &Session,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let p = self.palette();
        let moves = self.view.topology.moves();
        let card = |selector: &'static str| {
            chrome::card(p)
                .debug_selector(move || selector.into())
                .w_full()
                .flex_shrink_0()
                .p(px(if compact { 8. } else { 12. }))
                .shadow(chrome::floating_shadow(p))
                .flex()
                .flex_col()
                .gap_2()
        };
        let details =
            |id: String, cx: &mut Context<Self>| {
                self.button("move-details", "Details", true)
                    .debug_selector(|| "move-details".into())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.follow_move(id.clone(), window, cx)
                    }))
            };
        let latest = moves.and_then(|moves| {
            let id = session.id.as_str();
            moves.open(id).or_else(|| moves.latest(id))
        });
        let went = moves
            .and_then(|moves| moving::continued_on(session, &self.view.sessions.roster, moves));
        if let Some(m) = latest {
            // A mark says where it went; without one the move itself has to.
            let told = m.over()
                && (went.is_some()
                    || m.state == State::Cancelled && m.notes.is_empty() && m.why.is_empty()
                    || self.linked.moving.dismissed.contains(&m.id)
                    || wks_native::conversation::timing::now_ms() - m.updated_at > TOLD_FOR_MS);
            if !told {
                let undelivered = m.undelivered();
                let last = (m.notes.last().filter(|_| m.over()))
                    .filter(|note| Some(*note) != undelivered.as_ref())
                    .cloned();
                let put_away = m.over().then(|| {
                    let id = m.id.clone();
                    self.button("move-dismiss", "Dismiss", true)
                        .debug_selector(|| "move-dismiss".into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.linked.moving.dismissed.insert(id.clone());
                            cx.notify();
                        }))
                });
                return Some(
                    card("move-card")
                        .child(self.move_status(m))
                        .children(undelivered.into_iter().chain(last).map(|note| {
                            div()
                                .text_size(px(scale::META))
                                .text_color(rgb(p.muted))
                                .child(note)
                        }))
                        .child(
                            self.move_buttons(
                                m,
                                ["move-card-cancel", "move-card-resume", "move-card-open"],
                                put_away
                                    .into_iter()
                                    .chain([details(m.id.clone(), cx)])
                                    .collect(),
                                cx,
                            ),
                        ),
                );
            }
        }
        let went = went?;
        let with_notes = latest.filter(|m| {
            m.state == State::Done
                && m.new_session == went.session
                && !(m.notes.is_empty() && m.why.is_empty())
        });
        Some(
            card("continued-on").child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w(px(180.)).child(chrome::notice_line(
                        format!(
                            "This work goes on in a session on {}. What you write here stays here.",
                            went.place
                        ),
                        chrome::Tone::Info,
                        p,
                    )))
                    .children(with_notes.map(|m| details(m.id.clone(), cx)))
                    .children(went.session.map(|session| {
                        self.open_moved_button("continued-on-open", "Open", session, cx)
                    })),
            )
            .children(with_notes.and_then(Move::undelivered).map(|note| {
                div()
                    .debug_selector(|| "move-undelivered".into())
                    .text_size(px(scale::META))
                    .text_color(rgb(p.muted))
                    .child(note)
            })),
        )
    }

    /// Above the first message of a session that goes on with the work of one
    /// on another machine.
    pub(in crate::ui) fn render_moved_from(&self, cx: &mut Context<Self>) -> Option<Div> {
        let session = self.selected_session()?;
        let none = moving::Moves::default();
        let moves = self.view.topology.moves().unwrap_or(&none);
        let from = moving::moved_from(session, &self.view.sessions.roster, moves)?;
        let p = self.palette();
        let listed = from
            .session
            .filter(|session| self.rostered(session.as_str()).is_some());
        Some(
            div()
                .debug_selector(|| "moved-from".into())
                .w_full()
                .py_2()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap_2()
                .text_size(px(scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(format!("Continues a session from {}", from.place))
                .children(listed.map(|session| {
                    self.quiet_button("moved-from-open", "Open it", IconName::ArrowRight, true)
                        .debug_selector(|| "moved-from-open".into())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_moved(session.clone(), window, cx)
                        }))
                })),
        )
    }

    pub(in crate::ui) fn render_moving(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let focus = self.linked.moving.focus.as_ref()?;
        let p = self.palette();
        let (title, about, body, access, footer) = match self.linked.moving.dialog.as_ref()? {
            Dialog::Choose(choice) => {
                let session = self.rostered(choice.ask.session.as_str())?;
                let title = match fed::host_of(session.id.as_str()) {
                    Some(_) => "Continue on this computer",
                    None => "Continue on another machine",
                };
                let about = self.session_title(session);
                (
                    title,
                    about,
                    self.render_move_choice(choice, session, cx),
                    self.render_move_access(choice, session, cx),
                    self.render_move_choice_footer(choice, cx),
                )
            }
            Dialog::Follow(id) => {
                let found = self.view.topology.moves().and_then(|moves| moves.get(id));
                let title = "Continue on another machine";
                match found {
                    Some(m) => (
                        match m.to {
                            Some(_) => title,
                            None => "Continue on this computer",
                        },
                        self.rostered(m.session.as_str())
                            .map_or_else(|| m.title.clone(), |s| self.session_title(s)),
                        self.render_move_progress(m),
                        None,
                        self.render_move_progress_footer(m, cx),
                    ),
                    None => (
                        title,
                        String::new(),
                        div().child(self.render_move_unlisted()),
                        None,
                        self.move_footer()
                            .child(self.move_close_button("Close", cx)),
                    ),
                }
            }
        };
        // Why it did not start, next to the button that was pressed: the list
        // it was picked from may fill what is on screen.
        let refused = match &self.linked.moving.dialog {
            Some(Dialog::Choose(choice)) if !choice.refused.is_empty() => Some(
                div()
                    .id("move-start-error")
                    .debug_selector(|| "move-start-error".into())
                    .flex_shrink_0()
                    .max_h(px(120.))
                    .overflow_y_scroll()
                    .child(chrome::notice_line(
                        choice.refused.clone(),
                        chrome::Tone::Error,
                        p,
                    )),
            ),
            _ => None,
        };
        let card = div()
            .id("move-dialog")
            .debug_selector(|| "move-dialog".into())
            .track_focus(focus)
            .occlude()
            .w_full()
            .max_w(px(560.))
            .max_h(relative(0.9))
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .rounded(px(p.panel_radius))
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.surface))
            .shadow(chrome::floating_shadow(p))
            .text_color(rgb(p.text))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(scale::HEADING))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .when(!about.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(px(scale::META))
                                .text_color(rgb(p.muted))
                                .truncate()
                                .child(about),
                        )
                    }),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("move-dialog-body")
                            .debug_selector(|| "move-dialog-body".into())
                            .flex_1()
                            .min_h_0()
                            .pr_3()
                            .overflow_y_scroll()
                            .track_scroll(&self.linked.moving.scroll)
                            .child(body),
                    )
                    // Always there when there is more than fits.
                    .child(
                        div().absolute().inset_0().child(
                            Scrollbar::vertical(&self.linked.moving.scroll)
                                .scrollbar_show(ScrollbarShow::Always),
                        ),
                    ),
            )
            .children(refused)
            .children(access)
            .child(footer);
        Some(
            deferred(
                div()
                    .id("move-backdrop")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_4()
                    .bg(gpui::Hsla::from(rgb(p.shadow)).opacity(0.45))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.close_moving(cx);
                        }),
                    )
                    .child(card),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    /// The move that is followed is not in the last list, or there is none.
    fn render_move_unlisted(&self) -> Div {
        let topology = &self.view.topology;
        let (text, tone) = if !self.view.shell.connected {
            (
                "Not connected. The move is shown again once the hub answers.".to_owned(),
                chrome::Tone::Warning,
            )
        } else if let Some(why) = self.moves_unread() {
            (why, chrome::Tone::Warning)
        } else if topology.moves.is_loading() || topology.moves().is_none() {
            (
                "Reading how the move stands…".to_owned(),
                chrome::Tone::Loading,
            )
        } else {
            (
                "The hub does not list this move any more.".to_owned(),
                chrome::Tone::Info,
            )
        };
        chrome::notice_line(text, tone, self.palette()).debug_selector(move || match tone {
            chrome::Tone::Info => "move-gone".into(),
            _ => "move-unread".into(),
        })
    }

    fn move_footer(&self) -> Div {
        div().flex().flex_wrap().justify_end().gap_2()
    }

    fn move_close_button(&self, label: &'static str, cx: &mut Context<Self>) -> Stateful<Div> {
        self.button("move-close", label, true)
            .debug_selector(|| "move-close".into())
            .on_click(cx.listener(|this, _, _, cx| {
                this.close_moving(cx);
            }))
    }

    /// A titled part of the dialog.
    fn move_part(&self, title: &'static str) -> Div {
        let p = self.palette();
        div().w_full().min_w_0().flex().flex_col().gap_1().child(
            div()
                .text_size(px(scale::META))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(p.muted))
                .child(title),
        )
    }

    fn render_move_choice(
        &self,
        choice: &Choice,
        session: &Session,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let there = fed::host_of(session.id.as_str()).is_none();
        let to = moving::named(choice.ask.to.as_deref());
        let from = moving::named(fed::host_of(session.id.as_str()));
        let mut body = div().w_full().min_w_0().flex().flex_col().gap_4();
        if there {
            body = body.child(self.render_move_machines(choice, cx));
        }
        if !self.view.shell.connected {
            return body.child(chrome::notice_line(
                "Not connected to the hub.",
                chrome::Tone::Warning,
                p,
            ));
        }
        let state = self.move_checked(choice);
        let asking = matches!(state, Check::Asking);
        let checked = match (state, &choice.before) {
            (Check::Unasked, _) => return body,
            (Check::Asking, Some(before)) => &**before,
            (Check::Asking, None) => {
                return body.child(
                    chrome::notice_line(
                        format!("Looking at the project on {from} and on {to}…"),
                        chrome::Tone::Loading,
                        p,
                    )
                    .debug_selector(|| "move-checking".into()),
                );
            }
            (Check::Refused(why), _) => {
                return body.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(180.))
                                .debug_selector(|| "move-refused".into())
                                .child(chrome::notice_line(why.to_owned(), chrome::Tone::Error, p)),
                        )
                        .child(
                            self.quiet_button(
                                "move-check-again",
                                "Check again",
                                IconName::Redo,
                                true,
                            )
                            .debug_selector(|| "move-check-again".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.check_move(cx);
                            })),
                        ),
                );
            }
            (Check::Ready(checked), _) => checked,
        };
        if checked.project.is_none() {
            body = body.child(self.render_move_projects(choice, checked, to, cx));
        }
        let changes = match checked.changed_files {
            0 => "no uncommitted changes".to_owned(),
            n => format!(
                "{n} changed {} ({})",
                if n == 1 { "file" } else { "files" },
                wks_native::sessions::background_tasks::bytes_label(checked.changed_bytes)
            ),
        };
        let what = match checked.branch.is_empty() {
            true => format!("The last commit, {changes}"),
            false => format!("Branch {}, {changes}", checked.branch),
        };
        let line = |text: String| div().text_size(px(scale::BODY)).child(text);
        let quiet = |text: String| {
            div()
                .text_size(px(scale::META))
                .text_color(rgb(p.muted))
                .child(text)
        };
        body.child(
            self.move_part("What goes")
                .debug_selector(|| "move-goes".into())
                .child(line(what))
                .children(
                    checked
                        .project
                        .as_ref()
                        .map(|project| quiet(format!("Into {project} on {to}"))),
                )
                .child(quiet(format!(
                    "A new session goes on there, in a folder and on a branch of its own. This one stays on {from}, with its files and its branch."
                ))),
        )
        .child(self.render_left_behind(&checked.left))
        .child(
            self.move_part("What the new agent is told")
                .child(div().flex().child(self.segmented(
                    "move-brief",
                    Brief::ALL
                        .into_iter()
                        .map(|brief| (brief, brief.label().to_owned()))
                        .collect(),
                    choice.ask.brief,
                    |this, brief, _, cx| this.pick_brief(brief, cx),
                    cx,
                )))
                .children(choice.ask.brief.detail().map(|said| quiet(said.to_owned()))),
        )
        .when(asking, |d| {
            d.child(
                chrome::notice_line("Looking again…", chrome::Tone::Loading, p)
                    .debug_selector(|| "move-checking".into()),
            )
        })
        .when(!asking && !checked.notes.is_empty(), |d| {
            d.child(
                div()
                    .debug_selector(|| "move-notes".into())
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(
                        checked
                            .notes
                            .iter()
                            .map(|note| chrome::notice_line(note.clone(), chrome::Tone::Info, p)),
                    ),
            )
        })
        .when(
            choice.started.is_none() && self.view.topology.move_start.is_loading(),
            |d| {
                d.child(
                    chrome::notice_line(
                        "Another move is being started. You can continue once the hub has answered.",
                        chrome::Tone::Loading,
                        p,
                    )
                    .debug_selector(|| "move-start-busy".into()),
                )
            },
        )
    }

    /// The new session's access. Outside the part that scrolls: nobody should
    /// miss it, or start without having seen it.
    fn render_move_access(
        &self,
        choice: &Choice,
        session: &Session,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let checked = match (self.move_checked(choice), &choice.before) {
            (Check::Ready(checked), _) => checked,
            (Check::Asking, Some(before)) => before,
            _ => return None,
        };
        if !checked.full_access_now || !self.view.shell.connected {
            return None;
        }
        let p = self.palette();
        let to = moving::named(match fed::host_of(session.id.as_str()) {
            Some(_) => None,
            None => choice.ask.to.as_deref(),
        });
        Some(
            div()
                .debug_selector(|| "move-full-access".into())
                .flex_shrink_0()
                .flex()
                .items_start()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().text_size(px(scale::BODY)).child("Full access there too"))
                        .child(
                            div()
                                .text_size(px(scale::META))
                                .text_color(rgb(p.muted))
                                .child(format!(
                                    "This session runs without asking. The new one asks for permission on {to}, unless you turn this on."
                                )),
                        ),
                )
                .child(
                    Switch::new("move-full-access-switch")
                        .checked(choice.ask.full_access)
                        .disabled(choice.started.is_some())
                        .on_click(cx.listener(|this, on: &bool, _, cx| {
                            if let Some(Dialog::Choose(choice)) = &mut this.linked.moving.dialog
                                && choice.started.is_none()
                            {
                                choice.ask.full_access = *on;
                            }
                            cx.notify();
                        })),
                ),
        )
    }

    fn render_move_machines(&self, choice: &Choice, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let idle = choice.started.is_none();
        let machines = moving::machines(&self.view.topology);
        self.move_part("Machine")
            .children(machines.into_iter().enumerate().map(|(ix, m)| {
                let picked = choice.ask.to.as_ref() == Some(&m.name);
                let not_now = m.not_now();
                let can = not_now.is_none() && idle;
                let name = m.name.clone();
                self.move_row(("move-machine", ix), picked, can)
                    .debug_selector(move || format!("move-machine-{ix}"))
                    .child(div().flex_1().min_w_0().truncate().child(m.name))
                    .children(not_now.map(|why| {
                        div()
                            .flex_shrink_0()
                            .text_size(px(scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(why)
                    }))
                    .when(can && !picked, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(Dialog::Choose(choice)) = &mut this.linked.moving.dialog {
                                // The project and the access were for the other.
                                choice.ask = Ask {
                                    to: Some(name.clone()),
                                    ..choice.ask.checked_as()
                                };
                                choice.before = None;
                            }
                            this.check_move(cx);
                        }))
                    })
            }))
    }

    /// One pick of a list in the dialog.
    fn move_row(&self, id: impl Into<gpui::ElementId>, picked: bool, can: bool) -> Stateful<Div> {
        let p = self.palette();
        chrome::interactive_control(div().id(id), p, can)
            .w_full()
            .min_w_0()
            .px_2()
            .py_1()
            .rounded(px(p.control_radius))
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(scale::BODY))
            .text_color(rgb(if can || picked { p.text } else { p.disabled }))
            .when(picked, |d| d.bg(rgb(p.selected)))
            .when(can && !picked, |d| {
                d.hover(|d| d.bg(chrome::tonal(p, alpha::SUBTLE)))
            })
            .child(
                div()
                    .w(px(icon_size::MD))
                    .flex_shrink_0()
                    .children(picked.then(|| {
                        Icon::new(IconName::Check)
                            .size(px(icon_size::MD))
                            .text_color(rgb(p.accent))
                    })),
            )
    }

    fn render_move_projects(
        &self,
        choice: &Choice,
        checked: &Checked,
        to: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let idle = choice.started.is_none();
        self.move_part("Project")
            .debug_selector(|| "move-projects".into())
            .child(div().text_size(px(scale::META)).child(format!(
                "Pick the project on {to} that this work belongs to."
            )))
            .child(
                div()
                    .id("move-project-list")
                    .max_h(px(200.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(checked.candidates.iter().enumerate().map(|(ix, project)| {
                        let picked = choice.ask.project.as_ref() == Some(&project.path);
                        let path = project.path.clone();
                        self.move_row(("move-project", ix), picked, idle)
                            .debug_selector(move || format!("move-project-{ix}"))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().truncate().child(project.name.clone()))
                                    .child(
                                        div()
                                            .text_size(px(scale::CAPTION))
                                            .text_color(rgb(p.muted))
                                            .truncate()
                                            .child(project.shown_path()),
                                    ),
                            )
                            .children(project.why.map(|why| {
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(scale::CAPTION))
                                    .text_color(rgb(p.muted))
                                    .child(why)
                            }))
                            .when(idle, |d| {
                                d.on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(Dialog::Choose(choice)) =
                                        &mut this.linked.moving.dialog
                                    {
                                        choice.ask.project = Some(path.clone());
                                        // It was about the one before.
                                        choice.refused.clear();
                                    }
                                    cx.notify();
                                }))
                            })
                    })),
            )
    }

    fn render_left_behind(&self, left: &[Left]) -> Div {
        let p = self.palette();
        self.move_part("What stays behind")
            .debug_selector(|| "move-stays".into())
            .when(left.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(px(scale::BODY))
                        .child("Nothing was found that would stay behind."),
                )
            })
            .children(left.iter().map(|left| {
                div()
                    .min_w_0()
                    .child(div().text_size(px(scale::BODY)).child(left.what.clone()))
                    .when(!left.names.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(px(scale::META))
                                .text_color(rgb(p.muted))
                                .child(left.names.clone()),
                        )
                    })
            }))
    }

    fn render_move_choice_footer(&self, choice: &Choice, cx: &mut Context<Self>) -> Div {
        let sent = choice.started.is_some();
        let ready = matches!(self.move_checked(choice), Check::Ready(checked)
            if checked.project.is_some() || choice.ask.project.is_some());
        let busy = self.view.topology.move_start.is_loading();
        let can = ready && !sent && !busy && self.view.shell.connected;
        let label = if sent { "Starting…" } else { "Continue" };
        self.move_footer()
            .child(self.move_close_button(if sent { "Close" } else { "Cancel" }, cx))
            .child(
                self.primary_button("move-start", label, can)
                    .debug_selector(|| "move-start".into())
                    .when(can, |d| {
                        d.on_click(cx.listener(|this, _, _, cx| {
                            this.begin_move(cx);
                        }))
                    }),
            )
    }

    fn render_move_progress(&self, m: &Move) -> Div {
        let p = self.palette();
        let quiet = |text: String| {
            div()
                .text_size(px(scale::META))
                .text_color(rgb(p.muted))
                .child(text)
        };
        let from = moving::named(m.from.as_deref());
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_3()
            .child(self.move_status(m))
            .when(!m.branch.is_empty() && m.state != State::Cancelled, |d| {
                d.child(quiet(format!("On the branch {} there", m.branch)))
            })
            .when(!m.over(), |d| {
                d.child(quiet(if m.stopped() {
                    format!(
                        "Continue goes on where it stopped. The session on {from} stays there, and you can close this meanwhile."
                    )
                } else if m.cancelling {
                    format!("You can close this. The session on {from} stays there.")
                } else {
                    format!(
                        "You can close this: it goes on, and the session's chat shows how far it is. The session on {from} stays there."
                    )
                }))
            })
            .when(!m.notes.is_empty(), |d| {
                d.child(
                    div()
                        .debug_selector(|| "move-notes".into())
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(m.notes.iter().map(|note| {
                            chrome::notice_line(note.clone(), chrome::Tone::Info, p)
                        })),
                )
            })
    }

    fn render_move_progress_footer(&self, m: &Move, cx: &mut Context<Self>) -> Div {
        let close = self.move_close_button("Close", cx);
        self.move_buttons(
            m,
            ["move-cancel", "move-resume", "move-open"],
            vec![close],
            cx,
        )
    }
}
