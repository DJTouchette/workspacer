//! The Lookout row: the sidebar's one fixed row above Pinned (a dot at
//! the top of the collapsed rail). It shows the hub's Lookout status
//! (`lookout.status`, `lookout.changed`); a click opens the Lookout's
//! Session, or starts one (`lookout.open`) when it is off. The Lookout's own
//! session row is not listed again below it.
use super::sidebar::{rail_mark, rail_spinner};
use super::*;
use gpui::{AnyElement, MouseButton, Pixels, Point, Task};
use gpui_component::tooltip::Tooltip;
use wks_native::kernel::SessionId;
use wks_native::kernel::sidebar::mark::Mark;
use wks_native::requests::SessionsRequest;
use wks_native::sessions::lookout::{DEFAULT_ASSISTANT_NAME, LookoutState, LookoutStatus};

/// The Lookout row's height: a little under a session row's.
const ROW_HEIGHT: f32 = 52.;
/// The status dot, in the row and on the rail.
const DOT: f32 = 8.;
const RAIL_DOT: f32 = 12.;
/// The rail's Lookout mark: the size of a session's mark there.
const RAIL_MARK: f32 = 30.;
/// How long a start may take before the row stops saying "Starting…".
const START_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
/// The row's second line while the Lookout's own Session waits on the user.
const NEEDS_ANSWER: &str = "Needs your answer";

/// The Lookout row's window-local state.
#[derive(Default)]
pub(in crate::ui) struct LookoutUi {
    /// The newest `lookout.open` / `lookout.close` already handled; `None`
    /// until the first view, which skips what settled before this window.
    open_seen: Option<u64>,
    close_seen: Option<u64>,
    /// A start this window asked for, until its Session opens or it is
    /// given up.
    pending: Option<Pending>,
    /// The row's right-click menu, where it was opened.
    pub(in crate::ui) menu: Option<Point<Pixels>>,
    /// The Lookout Session the status last named, so a new one (a fresh
    /// conversation the hub started, when a message reset it) is followed.
    last_session: Option<SessionId>,
    /// The window shows `.0`, the Lookout's conversation the hub replaced
    /// with `.1`: `.1` opens once it is live, if the user is still there.
    follow: Option<(SessionId, SessionId)>,
}

/// A `lookout.open` this window sent.
struct Pending {
    /// What was open when the row was clicked: the started Lookout opens
    /// only if the user is still there.
    selection: Option<SessionId>,
    /// The connection it was asked on.
    connection: u64,
    /// The Session the hub answered with, once it has.
    opened: Option<SessionId>,
    /// The status held when the answer came, and whether one naming the
    /// opened Session (and on) was seen since.
    status_at_answer: Option<LookoutStatus>,
    seen_on: bool,
    /// Gives up after [`START_TIMEOUT`]; dropped with the pending start.
    _timeout: Task<()>,
}

impl Workspace {
    /// The assistant's display name (`lookout.status`'s `name`): what every
    /// user-facing word about the Lookout says. "Juno" until the hub says.
    pub(in crate::ui) fn assistant_name(&self) -> String {
        self.view
            .sessions
            .lookout()
            .map_or_else(|| DEFAULT_ASSISTANT_NAME.to_owned(), |s| s.name.clone())
    }

    /// The collapsed rail mark's tooltip: "Juno · 2 need you".
    pub(in crate::ui) fn lookout_rail_tip(&self, summary: &str) -> String {
        format!("{} · {summary}", self.assistant_name())
    }

    /// The row menu's "Close Juno".
    pub(in crate::ui) fn lookout_close_label(&self) -> String {
        format!("Close {}", self.assistant_name())
    }

    /// Whether the sidebar shows the Lookout row: on a hub
    /// that has the Lookout, with no project or host filter, and a search
    /// (if any) that matches the assistant's name or "lookout".
    pub(in crate::ui) fn lookout_shown(&self, cx: &App) -> bool {
        if self.view.sessions.lookout().is_none()
            || self.project_filter.is_some()
            || self.host_filtered()
        {
            return false;
        }
        let query = self.search.read(cx).value().trim().to_lowercase();
        query.is_empty()
            || "lookout".contains(&query)
            || self.assistant_name().to_lowercase().contains(&query)
    }

    /// The Lookout row is a keyboard stop only while its Session is live:
    /// arrowing past an Off or ended Lookout must not start one.
    pub(in crate::ui) fn lookout_key_stop(&self, cx: &App) -> bool {
        self.lookout_shown(cx)
            && self
                .view
                .sessions
                .lookout()
                .and_then(|status| status.open_session())
                .is_some_and(|id| self.lookout_live(id))
    }

    /// The selection a click or a key moves away from.
    fn lookout_selection(&self) -> Option<SessionId> {
        self.navigation_selected
            .as_ref()
            .or(self.view.sessions.selected.as_ref())
            .cloned()
    }

    /// A `lookout.open` is on its way, or its Session is not open yet.
    fn lookout_starting(&self) -> bool {
        self.view.sessions.lookout_open.is_loading() || self.lookout.pending.is_some()
    }

    /// The Lookout's own Session's row, when the roster has it.
    pub(in crate::ui) fn lookout_session(&self) -> Option<&Session> {
        let id = self.view.sessions.lookout()?.session_id.as_ref()?;
        self.view.sessions.roster.iter().find(|s| s.id == *id)
    }

    /// `id` is listed and has not ended: opening it shows a live Session.
    fn lookout_live(&self, id: &SessionId) -> bool {
        self.view
            .sessions
            .roster
            .iter()
            .any(|s| s.id == *id && !s.stopped())
    }

    /// The Lookout's own Session waits on an approval or an answer.
    fn lookout_needs_answer(&self) -> bool {
        self.lookout_session()
            .is_some_and(|s| !s.stopped() && (s.approval.is_some() || s.questions.is_some()))
    }

    /// The Lookout's own Session, when it waits on the user and its row
    /// stands for it in the sidebar (it is listed nowhere else).
    pub(in crate::ui) fn lookout_needing_answer(&self, cx: &App) -> Option<&Session> {
        if !self.lookout_shown(cx) || !self.lookout_needs_answer() {
            return None;
        }
        self.lookout_session()
            .filter(|s| self.view.sessions.hidden_by_lookout(s))
    }

    /// What the Lookout's own Session is marked with, as an ordinary row is.
    /// Not its question: the dot and the second line say that.
    pub(in crate::ui) fn lookout_mark(&self) -> Option<Mark> {
        self.lookout_session()
            .and_then(|own| self.row_mark(own))
            .filter(|_| !self.lookout_needs_answer())
    }

    /// The word and colour of the Lookout's own Session when its turn did not
    /// end well: said in the second line while nothing in the fleet needs the
    /// user.
    pub(in crate::ui) fn lookout_trouble(&self, status: &LookoutStatus) -> Option<(&str, u32)> {
        let bad = matches!(self.lookout_mark(), Some(Mark::Failed | Mark::Waiting));
        self.lookout_session()
            .filter(|_| status.at_ease() && bad)
            .map(|own| self.status_of(own, self.palette()))
    }

    /// The dot's state: the Lookout's own question outranks the fleet's.
    fn lookout_dot_state(&self, status: &LookoutStatus) -> LookoutState {
        if self.lookout_needs_answer() {
            LookoutState::NeedsYou
        } else {
            status.state
        }
    }

    /// The Lookout row's second line, while it is shown.
    pub(in crate::ui) fn lookout_summary(&self, cx: &App) -> Option<String> {
        if !self.lookout_shown(cx) {
            return None;
        }
        let status = self.view.sessions.lookout()?;
        Some(if self.lookout_starting() {
            "Starting…".into()
        } else if self.lookout_needs_answer() {
            NEEDS_ANSWER.into()
        } else if status.state == LookoutState::Off && !self.lookout_can_open() {
            "Off".into()
        } else if let Some((word, _)) = self.lookout_trouble(status) {
            word.to_owned()
        } else if status.at_ease() && self.lookout_session().is_some_and(|s| self.paused(s)) {
            "Paused · nothing needs you".into()
        } else {
            status.summary()
        })
    }

    /// Whether a click may start the Lookout here.
    fn lookout_can_open(&self) -> bool {
        !self.demo
            && self.view.shell.connected
            && self
                .view
                .may_call(wks_native::kernel::methods::LOOKOUT_OPEN)
    }

    /// Whether opening the Lookout does anything here, in whichever view: it
    /// has a conversation to show, or this connection may start one.
    pub(in crate::ui) fn lookout_reachable(&self) -> bool {
        self.view
            .sessions
            .lookout()
            .is_some_and(|status| self.lookout_can_open() || status.open_session().is_some())
    }

    /// The dot's colour for `state`: hollow when off.
    fn lookout_dot(&self, state: LookoutState, size: f32) -> Div {
        let p = self.palette();
        let dot = div().w(px(size)).h(px(size)).flex_shrink_0().rounded_full();
        match state {
            LookoutState::Off => dot.border_1().border_color(rgb(p.muted)),
            LookoutState::Idle | LookoutState::Noticing => dot.bg(rgb(p.muted)),
            LookoutState::NeedsYou => dot.bg(rgb(p.warning)),
        }
    }

    /// The Lookout's Session is the one open in this window.
    pub(in crate::ui) fn lookout_active(&self) -> bool {
        let Some(id) = self
            .view
            .sessions
            .lookout()
            .and_then(|status| status.session_id.as_ref())
        else {
            return false;
        };
        self.navigation_selected
            .as_ref()
            .or(self.view.sessions.selected.as_ref())
            == Some(id)
            && (self.navigation_selected.is_some() || self.view.sessions.child.is_none())
    }

    /// The row's (and the rail dot's, and ↑/↓/Home's) click: open the
    /// Lookout's Session while it is live, or ask the hub to open it
    /// (`lookout.open` resumes a recorded one that ended, or starts one).
    pub(in crate::ui) fn click_lookout(&mut self, cx: &mut Context<Self>) {
        let Some(status) = self.view.sessions.lookout() else {
            return;
        };
        let recorded = status.open_session().cloned();
        if let Some(id) = recorded.clone()
            && self.lookout_live(&id)
        {
            self.open_lookout_session(id, cx);
            return;
        }
        if self.lookout_starting() {
            return;
        }
        if !self.lookout_can_open() {
            // Nothing can resume it here: its conversation still reads.
            if let Some(id) = recorded {
                self.open_lookout_session(id, cx);
            }
            return;
        }
        self.send_open_lookout(false, cx);
    }

    /// Ask the hub to open the Lookout (`lookout.open`; `fresh`: in a new
    /// conversation), and open the Session it answers with once it is live,
    /// if the user is still where they asked.
    fn send_open_lookout(&mut self, fresh: bool, cx: &mut Context<Self>) {
        let timeout = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(START_TIMEOUT).await;
            let _ = this.update(cx, |this, cx| {
                if this.lookout.pending.take().is_some() {
                    this.extras.notice = format!("{} did not start", this.assistant_name());
                    cx.notify();
                }
            });
        });
        self.lookout.pending = Some(Pending {
            selection: self.lookout_selection(),
            connection: self.view.shell.connection,
            opened: None,
            status_at_answer: None,
            seen_on: false,
            _timeout: timeout,
        });
        self.request(
            SessionsRequest::OpenLookout {
                provider: None,
                model: None,
                fresh,
            },
            cx,
        );
    }

    /// The row menu's "Start fresh conversation": the hub ends the
    /// Lookout's conversation and starts a new one (keeping the user's
    /// notes and a recap), and the new one opens here.
    pub(in crate::ui) fn start_fresh_lookout(&mut self, cx: &mut Context<Self>) {
        self.lookout.menu = None;
        if !self.lookout_freshable() || self.lookout_starting() {
            cx.notify();
            return;
        }
        self.send_open_lookout(true, cx);
    }

    /// A fresh conversation can be asked for here: one is recorded and this
    /// connection may open the Lookout.
    fn lookout_freshable(&self) -> bool {
        self.lookout_can_open()
            && self
                .view
                .sessions
                .lookout()
                .is_some_and(|status| status.session_id.is_some())
    }

    /// Follow the Lookout to a new conversation the hub started (a reset on
    /// send, or from another client) while this window shows the old one:
    /// the new one opens once it is live, unless the user moved on.
    fn follow_lookout(&mut self, cx: &mut Context<Self>) {
        let current = self
            .view
            .sessions
            .lookout()
            .and_then(|status| status.session_id.clone());
        if let (Some(previous), Some(now)) = (self.lookout.last_session.clone(), current.clone())
            && previous != now
            && self.lookout_selection().as_ref() == Some(&previous)
        {
            self.lookout.follow = Some((previous, now));
        }
        if current.is_some() {
            self.lookout.last_session = current;
        }
        let Some((from, to)) = self.lookout.follow.clone() else {
            return;
        };
        if self.lookout_selection().as_ref() != Some(&from) {
            self.lookout.follow = None;
        } else if self.lookout_live(&to) {
            self.lookout.follow = None;
            self.open_lookout_session(to, cx);
        }
    }

    /// Open `id` the way a session row does.
    fn open_lookout_session(&mut self, id: SessionId, cx: &mut Context<Self>) {
        self.new_session = false;
        self.screen = Screen::Conversation;
        self.command(Command::Select(id), cx);
    }

    /// After each view: say why an open or close failed, and open a started
    /// Lookout once its Session is live (if the user is still where they
    /// clicked).
    pub(in crate::ui) fn sync_lookout(&mut self, cx: &mut Context<Self>) {
        if !self.view.shell.connected || !self.lookout_shown(cx) {
            self.lookout.menu = None;
        }
        self.follow_lookout(cx);
        // A start asked of another connection is never awaited on this one.
        if self.lookout.pending.as_ref().is_some_and(|pending| {
            !self.view.shell.connected || pending.connection != self.view.shell.connection
        }) {
            self.lookout.pending = None;
        }
        let open = &self.view.sessions.lookout_open;
        match self.lookout.open_seen {
            // A new window: what settled before it belongs to another.
            None => self.lookout.open_seen = Some(open.number),
            Some(seen) if open.number > seen && !open.loading => {
                self.lookout.open_seen = Some(open.number);
                if let Some(error) = open.failure() {
                    self.extras.notice =
                        format!("Could not start {}: {error}", self.assistant_name());
                    self.lookout.pending = None;
                } else if let Some(opened) = open.ready()
                    && let Some(pending) = self.lookout.pending.as_mut()
                    && pending.opened.is_none()
                {
                    pending.opened = Some(opened.session_id.clone());
                    pending.status_at_answer = self.view.sessions.lookout().cloned();
                }
            }
            Some(_) => {}
        }
        let close = &self.view.sessions.lookout_close;
        match self.lookout.close_seen {
            None => self.lookout.close_seen = Some(close.number),
            Some(seen) if close.number > seen && !close.loading => {
                self.lookout.close_seen = Some(close.number);
                if let Some(error) = close.failure() {
                    self.extras.notice =
                        format!("Could not close {}: {error}", self.assistant_name());
                }
            }
            Some(_) => {}
        }
        let Some(id) = self
            .lookout
            .pending
            .as_ref()
            .and_then(|pending| pending.opened.clone())
        else {
            return;
        };
        // The hub leaves one its idle shutdown paused as it is: its next
        // message wakes it, so its conversation opens without a process.
        let paused = self
            .view
            .sessions
            .roster
            .iter()
            .any(|s| s.id == id && self.paused(s));
        if paused || self.lookout_live(&id) {
            let pending = self.lookout.pending.take();
            if pending.is_some_and(|pending| pending.selection == self.lookout_selection()) {
                self.open_lookout_session(id, cx);
            }
            return;
        }
        // The hub moved on: another Lookout is recorded, or this one went
        // off after it was on.
        let status = self.view.sessions.lookout().cloned();
        let Some(pending) = self.lookout.pending.as_mut() else {
            return;
        };
        let Some(status) = status else {
            return;
        };
        if status.open_session() == Some(&id) {
            pending.seen_on = true;
        }
        let changed = pending.status_at_answer.as_ref() != Some(&status);
        let elsewhere = status.session_id.as_ref().is_some_and(|named| *named != id);
        if (changed && elsewhere) || (pending.seen_on && status.state == LookoutState::Off) {
            self.lookout.pending = None;
        }
    }

    /// The Lookout row, above the session list.
    pub(in crate::ui) fn render_lookout_row(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let summary = self.lookout_summary(cx)?;
        let status = self.view.sessions.lookout()?;
        let p = self.palette();
        let active = self.lookout_active();
        let starting = self.lookout_starting();
        let state = self.lookout_dot_state(status);
        // Its own Session's activity, read the way a session row reads it.
        let mark = self.lookout_mark();
        let trouble = self.lookout_trouble(status).map(|(_, color)| color);
        Some(
            div()
                .h(px(ROW_HEIGHT))
                .px_2()
                .pb_1()
                .flex_shrink_0()
                .child(
                    chrome::interactive_control(div().id("sidebar-lookout"), p, true)
                        .debug_selector(|| "sidebar-lookout".into())
                        .h_full()
                        .px_3()
                        .rounded(px(p.control_radius))
                        .cursor_pointer()
                        .border_1()
                        .border_color(rgb(p.border))
                        .flex()
                        .items_center()
                        .gap_3()
                        .when(active, |d| d.bg(rgb(p.selected)))
                        .hover(move |style| {
                            style.bg(rgb(if active { p.selected } else { p.surface }))
                        })
                        .child(if starting {
                            brand_spinner(12., p)
                        } else {
                            self.lookout_dot(state, DOT)
                                .debug_selector(move || format!("sidebar-lookout-dot-{state:?}"))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(scale::LABEL))
                                                .font_weight(if active {
                                                    FontWeight::SEMIBOLD
                                                } else {
                                                    FontWeight::MEDIUM
                                                })
                                                .debug_selector(|| "sidebar-lookout-name".into())
                                                .child(status.name.clone()),
                                        )
                                        .when(mark == Some(Mark::Working), |d| {
                                            d.child(
                                                div()
                                                    .debug_selector(|| {
                                                        "sidebar-lookout-working".into()
                                                    })
                                                    .child(brand_spinner(12., p)),
                                            )
                                        })
                                        .when_some(
                                            mark.filter(|mark| *mark != Mark::Working),
                                            |d, mark| {
                                                d.child(session_mark(mark, p).debug_selector(
                                                    move || {
                                                        format!("sidebar-lookout-{}", mark.id())
                                                    },
                                                ))
                                            },
                                        ),
                                )
                                .child(
                                    div()
                                        .debug_selector(|| "sidebar-lookout-summary".into())
                                        .truncate()
                                        .text_size(px(scale::CAPTION))
                                        .text_color(rgb(p.legible(
                                            match state {
                                                LookoutState::NeedsYou => p.warning,
                                                _ => trouble.unwrap_or(p.muted),
                                            },
                                            if active { p.selected } else { p.base },
                                        )))
                                        .child(summary),
                                ),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.open_lookout_menu(event.position, cx);
                            }),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.click_lookout(cx))),
                )
                .into_any_element(),
        )
    }

    /// The collapsed rail's Lookout mark: its dot in a ring, the row's
    /// second line as its tooltip, and what its own Session is marked with.
    pub(in crate::ui) fn render_lookout_rail(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let summary = self.lookout_summary(cx)?;
        let status = self.view.sessions.lookout()?;
        let p = self.palette();
        let active = self.lookout_active();
        let state = self.lookout_dot_state(status);
        let tip = self.lookout_rail_tip(&summary);
        Some(
            chrome::interactive_control(div().id("sidebar-lookout-rail"), p, true)
                .debug_selector(|| "sidebar-lookout-rail".into())
                .flex_shrink_0()
                .relative()
                .w(px(RAIL_MARK))
                .h(px(RAIL_MARK))
                .rounded_full()
                .cursor_pointer()
                // Its ring is a layer of its own, under the mark: a border is
                // painted over the children. Out to the edge, over the room
                // the focus ring keeps.
                .child(
                    div()
                        .absolute()
                        .inset(px(-2.))
                        .child(
                            div()
                                .size_full()
                                .rounded_full()
                                .border_1()
                                .border_color(rgb(p.border))
                                .bg(rgb(if active { p.selected } else { p.base }))
                                .hover(move |s| s.bg(rgb(p.selected)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(if self.lookout_starting() {
                                    brand_spinner(10., p)
                                } else {
                                    self.lookout_dot(state, RAIL_DOT)
                                }),
                        )
                        .when_some(self.lookout_mark(), |d, mark| {
                            let shown = match mark {
                                Mark::Working => rail_spinner(p),
                                mark => rail_mark(mark, p),
                            };
                            d.child(shown.debug_selector(move || {
                                format!("sidebar-lookout-rail-{}", mark.id())
                            }))
                        }),
                )
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.open_lookout_menu(event.position, cx);
                    }),
                )
                .on_click(cx.listener(|this, _, _, cx| this.click_lookout(cx)))
                .into_any_element(),
        )
    }

    /// The menu offers only "Close Juno", so it opens only while one is
    /// recorded (and this connection may close it).
    fn lookout_closable(&self) -> bool {
        !self.demo
            && self.view.shell.connected
            && self
                .view
                .may_call(wks_native::kernel::methods::LOOKOUT_CLOSE)
            && self
                .view
                .sessions
                .lookout()
                .is_some_and(|status| status.session_id.is_some())
    }

    pub(in crate::ui) fn open_lookout_menu(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if !(self.lookout_closable() || self.lookout_freshable()) || !self.lookout_shown(cx) {
            return;
        }
        self.nav_menu = None;
        self.links.menu = None;
        self.session_menu = None;
        self.lookout.menu = Some(position);
        cx.notify();
    }

    /// End the Lookout (`lookout.close`); its status follows as an event.
    pub(in crate::ui) fn close_lookout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.lookout.menu = None;
        if !self.lookout_closable() {
            cx.notify();
            return;
        }
        // Her place in a split goes to the chats beside her.
        let juno = self
            .view
            .sessions
            .lookout()
            .and_then(|s| s.session_id.clone());
        if let Some(juno) = juno.filter(|id| self.in_open_split(id.as_str())) {
            self.close_in_split(juno.as_str(), window, cx);
        }
        self.request(SessionsRequest::CloseLookout, cx);
    }

    /// The Lookout row's right-click menu: the shared menu's surface and
    /// rows, "Start fresh conversation" and "Close Juno".
    pub(in crate::ui) fn render_lookout_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        use super::session_menu::{menu_closer, menu_layer, menu_row, menu_surface};
        let position = self.lookout.menu?;
        if !self.lookout_shown(cx) {
            return None;
        }
        let p = self.palette();
        let list = self
            .with_menu_keys(menu_surface("lookout-menu", p), cx)
            .when(self.lookout_freshable(), |list| {
                list.child(
                    self.menu_stop(
                        0,
                        "lookout-menu-fresh",
                        menu_row(
                            "lookout-menu-fresh",
                            "lookout-menu-fresh".into(),
                            IconName::Redo,
                            "Start fresh conversation",
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.start_fresh_lookout(cx))),
                    ),
                )
            })
            .when(self.lookout_closable(), |list| {
                list.child(
                    self.menu_stop(
                        usize::from(self.lookout_freshable()),
                        "lookout-menu-close",
                        menu_row(
                            "lookout-menu-close",
                            "lookout-menu-close".into(),
                            IconName::CircleX,
                            self.lookout_close_label(),
                            true,
                            p,
                        )
                        .on_click(
                            cx.listener(|this, _, window, cx| this.close_lookout(window, cx)),
                        ),
                    ),
                )
            });
        let close = menu_closer(cx, |this| this.lookout.menu = None);
        Some(menu_layer(
            "lookout-menu-backdrop",
            position,
            list,
            close,
            window,
        ))
    }
}
