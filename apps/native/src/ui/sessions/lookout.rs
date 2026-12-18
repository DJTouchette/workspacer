//! The Lookout row: the Triage view's one fixed row above Pinned (a dot at
//! the top of the collapsed rail). It shows the hub's Lookout status
//! (`lookout.status`, `lookout.changed`); a click opens the Lookout's
//! Session, or starts one (`lookout.open`) when it is off. The Lookout's own
//! session row is not listed again below it. The Status view shows none of
//! this.
use super::*;
use gpui::{AnyElement, MouseButton, Pixels, Point};
use gpui_component::tooltip::Tooltip;
use wks_native::kernel::SessionId;
use wks_native::requests::SessionsRequest;
use wks_native::sessions::lookout::LookoutState;
use wks_native::shell::navigation::SidebarView;

/// The Lookout row's height: a little under a session row's.
const ROW_HEIGHT: f32 = 52.;
/// The status dot, in the row and on the rail.
const DOT: f32 = 8.;
const RAIL_DOT: f32 = 12.;
/// The rail's Lookout mark: the size of a session's mark there.
const RAIL_MARK: f32 = 30.;

/// The Lookout row's window-local state.
#[derive(Default)]
pub(in crate::ui) struct LookoutUi {
    /// The newest `lookout.open` / `lookout.close` already handled; `None`
    /// until the first view, which skips what settled before this window.
    open_seen: Option<u64>,
    close_seen: Option<u64>,
    /// A started Lookout to open once its row is listed.
    pending: Option<SessionId>,
    /// The row's right-click menu, where it was opened.
    pub(in crate::ui) menu: Option<Point<Pixels>>,
}

impl Workspace {
    /// Whether the sidebar shows the Lookout row: the Triage view, on a hub
    /// that has the Lookout.
    pub(in crate::ui) fn lookout_shown(&self) -> bool {
        self.settings.sidebar_view == SidebarView::Triage && self.view.sessions.lookout().is_some()
    }

    /// A `lookout.open` is on its way, or its Session is not listed yet.
    fn lookout_starting(&self) -> bool {
        self.view.sessions.lookout_open.is_loading() || self.lookout.pending.is_some()
    }

    /// The Lookout row's second line, while it is shown.
    pub(in crate::ui) fn lookout_summary(&self) -> Option<String> {
        if !self.lookout_shown() {
            return None;
        }
        let status = self.view.sessions.lookout()?;
        Some(if self.lookout_starting() {
            "Starting…".into()
        } else if status.state == LookoutState::Off && !self.lookout_can_open() {
            "Off".into()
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

    /// The dot's colour for `state`: hollow when off.
    fn lookout_dot(&self, state: LookoutState, size: f32) -> Div {
        let p = self.palette();
        let dot = div().w(px(size)).h(px(size)).flex_shrink_0().rounded_full();
        match state {
            LookoutState::Off => dot.border_1().border_color(rgb(p.muted)),
            LookoutState::Idle => dot.bg(rgb(p.muted)),
            LookoutState::Noticing => dot.bg(rgb(p.accent)),
            LookoutState::NeedsYou => dot.bg(rgb(p.warning)),
        }
    }

    /// The Lookout's Session is the one open in this window.
    fn lookout_active(&self) -> bool {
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

    /// The row's (and the rail dot's) click: open the Lookout's Session, or
    /// start it when it is off.
    pub(in crate::ui) fn click_lookout(&mut self, cx: &mut Context<Self>) {
        let Some(status) = self.view.sessions.lookout() else {
            return;
        };
        if let Some(id) = status.open_session().cloned() {
            self.open_lookout_session(id, cx);
            return;
        }
        if self.lookout_starting() || !self.lookout_can_open() {
            return;
        }
        self.request(
            SessionsRequest::OpenLookout {
                provider: None,
                model: None,
            },
            cx,
        );
    }

    /// Open `id` the way a session row does.
    fn open_lookout_session(&mut self, id: SessionId, cx: &mut Context<Self>) {
        self.new_session = false;
        self.screen = Screen::Conversation;
        self.command(Command::Select(id), cx);
    }

    /// After each view: say why an open or close failed, and open a started
    /// Lookout once its Session is listed.
    pub(in crate::ui) fn sync_lookout(&mut self, cx: &mut Context<Self>) {
        if !self.view.shell.connected {
            self.lookout.pending = None;
            self.lookout.menu = None;
        }
        let open = &self.view.sessions.lookout_open;
        match self.lookout.open_seen {
            // A new window: what settled before it belongs to another.
            None => self.lookout.open_seen = Some(open.number),
            Some(seen) if open.number > seen && !open.loading => {
                self.lookout.open_seen = Some(open.number);
                if let Some(error) = open.failure() {
                    self.extras.notice = format!("Could not start the Lookout: {error}");
                } else if let Some(opened) = open.ready() {
                    self.lookout.pending = Some(opened.session_id.clone());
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
                    self.extras.notice = format!("Could not close the Lookout: {error}");
                }
            }
            Some(_) => {}
        }
        if let Some(id) = self.lookout.pending.clone()
            && self.view.sessions.roster.iter().any(|s| s.id == id)
        {
            self.lookout.pending = None;
            self.open_lookout_session(id, cx);
        }
    }

    /// The Triage view's Lookout row, above the session list.
    pub(in crate::ui) fn render_lookout_row(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let summary = self.lookout_summary()?;
        let status = self.view.sessions.lookout()?;
        let p = self.palette();
        let active = self.lookout_active();
        let starting = self.lookout_starting();
        let state = status.state;
        let unreachable = !self.view.shell.connected;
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
                        .when(unreachable, |d| d.text_color(rgb(p.disabled)))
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
                                        .truncate()
                                        .text_size(px(scale::LABEL))
                                        .font_weight(if active {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .child("Lookout"),
                                )
                                .child(
                                    div()
                                        .debug_selector(|| "sidebar-lookout-summary".into())
                                        .truncate()
                                        .text_size(px(scale::CAPTION))
                                        .text_color(rgb(match state {
                                            LookoutState::NeedsYou => p.warning,
                                            _ => p.muted,
                                        }))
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
    /// second line as its tooltip.
    pub(in crate::ui) fn render_lookout_rail(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let summary = self.lookout_summary()?;
        let status = self.view.sessions.lookout()?;
        let p = self.palette();
        let active = self.lookout_active();
        let tip = format!("Lookout · {summary}");
        Some(
            chrome::interactive_control(div().id("sidebar-lookout-rail"), p, true)
                .debug_selector(|| "sidebar-lookout-rail".into())
                .flex_shrink_0()
                .w(px(RAIL_MARK))
                .h(px(RAIL_MARK))
                .rounded_full()
                .border_1()
                .border_color(rgb(p.border))
                .bg(rgb(if active { p.selected } else { p.base }))
                .hover(move |s| s.bg(rgb(p.selected)))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .child(if self.lookout_starting() {
                    brand_spinner(10., p)
                } else {
                    self.lookout_dot(status.state, RAIL_DOT)
                })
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

    /// The menu offers only Close Lookout, so it opens only while one is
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
        if !self.lookout_closable() {
            return;
        }
        self.nav_menu = None;
        self.links.menu = None;
        self.session_menu = None;
        self.lookout.menu = Some(position);
        cx.notify();
    }

    /// End the Lookout (`lookout.close`); its status follows as an event.
    pub(in crate::ui) fn close_lookout(&mut self, cx: &mut Context<Self>) {
        self.lookout.menu = None;
        if !self.lookout_closable() {
            cx.notify();
            return;
        }
        self.request(SessionsRequest::CloseLookout, cx);
    }

    /// The Lookout row's right-click menu.
    pub(in crate::ui) fn render_lookout_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let position = self.lookout.menu?;
        if !self.lookout_shown() {
            return None;
        }
        let p = self.palette();
        let workspace = cx.entity().downgrade();
        let close = move |_: &gpui::MouseDownEvent, _: &mut Window, cx: &mut App| {
            let _ = workspace.update(cx, |this, cx| {
                this.lookout.menu = None;
                cx.notify();
            });
        };
        let list = div()
            .id("lookout-menu")
            .debug_selector(|| "lookout-menu".into())
            .min_w(px(200.))
            .p_1()
            .flex()
            .flex_col()
            .rounded(px(p.control_radius))
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.surface))
            .shadow(chrome::floating_shadow(p))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                chrome::interactive_control(div().id("lookout-menu-close"), p, true)
                    .debug_selector(|| "lookout-menu-close".into())
                    .px_2()
                    .py(px(6.))
                    .rounded(px(p.control_radius))
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .text_size(px(scale::META))
                    .text_color(rgb(p.error))
                    .hover(|d| d.bg(rgb(p.selected)))
                    .child(
                        Icon::new(IconName::CircleX)
                            .size(px(icon_size::MD))
                            .text_color(rgb(p.error)),
                    )
                    .child(div().flex_1().child("Close Lookout"))
                    .on_click(cx.listener(|this, _, _, cx| this.close_lookout(cx))),
            );
        let layer = div()
            .id("lookout-menu-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(MouseButton::Left, close.clone())
            .on_mouse_down(MouseButton::Right, close)
            .child(
                gpui::anchored()
                    .anchor(gpui::Corner::TopLeft)
                    .position(position)
                    .snap_to_window_with_margin(px(8.))
                    .child(list),
            );
        Some(gpui::deferred(layer).with_priority(2).into_any_element())
    }
}
