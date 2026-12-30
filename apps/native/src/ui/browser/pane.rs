//! The browser pane: toolbar, tabs, the live strip, and what fills the rest
//! (the page, or the recordings). It owns the lease on its browser's frames
//! and draws them itself, so a frame redraws this view and nothing else.
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{AnyElement, Pixels, RenderImage, WeakEntity};
use gpui_component::{
    Icon, IconName, Sizable as _,
    input::{Input, InputEvent, InputState},
    tooltip::Tooltip,
};
use wks_native::browser::{
    self, BrowserState, Driver, Go, address,
    feed::Feed,
    frame::Picture,
    input::{self, Button},
};

use super::{ELLIPSIS, PAGE_SIZE, RECORDINGS, ROTATE, icon, recordings::Shelf};
use crate::ui::{Workspace, kit::chrome, *};

/// Below this the toolbar's rarer buttons move into its menu.
const ROOMY: f32 = 600.;
/// A page is laid out again once its room has kept still this long.
const SETTLE: Duration = Duration::from_millis(140);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Place {
    Docked,
    Window,
}

/// How large the page is laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum PageSize {
    /// As it is: looking at an agent's page never changes it.
    AsIs,
    /// As large as the room it is shown in.
    Fit,
    Desktop,
    Phone,
}

impl PageSize {
    const CHOICES: [(Self, &'static str, &'static str); 3] = [
        (Self::Fit, "browser-size-fit", "Fit pane"),
        (Self::Desktop, "browser-size-desktop", "Desktop 1280 × 800"),
        (Self::Phone, "browser-size-phone", "Phone 390 × 844"),
    ];

    pub(super) fn css(self, room: (f32, f32)) -> Option<(u32, u32)> {
        match self {
            Self::AsIs => None,
            Self::Fit => Some((
                room.0.round().max(200.) as u32,
                room.1.round().max(150.) as u32,
            )),
            Self::Desktop => Some((1280, 800)),
            Self::Phone => Some((390, 844)),
        }
    }
}

/// A picture on its way to, or on, the screen.
pub(super) struct Shot {
    pub image: Arc<RenderImage>,
    pub css: (f32, f32),
}

impl Shot {
    pub fn new(picture: Picture) -> Option<Self> {
        let (width, height) = picture.size;
        let pixels = image::RgbaImage::from_raw(width, height, picture.bgra)?;
        Some(Self {
            image: Arc::new(RenderImage::new([image::Frame::new(pixels)])),
            css: picture.css,
        })
    }
}

/// Where the agent last acted, and when this window heard of it.
#[derive(Clone, Copy)]
pub(super) struct Mark {
    pub at: u64,
    pub point: Option<(f32, f32)>,
    pub seen: Instant,
}

/// Of a stopped session: whether it is paused, and the machine it can only be
/// resumed on.
pub(super) type Rest = Option<(bool, Option<String>)>;

pub(in crate::ui) struct BrowserPane {
    pub(super) workspace: WeakEntity<Workspace>,
    pub(super) controller: Controller,
    feed: Arc<Feed>,
    pub(super) session: String,
    pub(super) place: Place,
    showing: bool,
    /// What the hub last said, as the workspace handed it over.
    pub(super) state: BrowserState,
    pub(super) connected: bool,
    /// The machine the browser runs on is linked, or is this one.
    pub(super) linked: bool,
    /// What [`Workspace::browser_rest`] said of its session.
    rest: Rest,
    /// The size chosen for each browser looked at.
    sizes: HashMap<String, PageSize>,
    /// What the last watch asked for.
    asked: Option<(Option<(u32, u32)>, u32)>,
    settle: Option<Task<()>>,
    frames: Option<Task<()>>,
    pub(super) shot: Option<Shot>,
    pub(super) unreadable: Option<String>,
    pub(super) mark: Option<Mark>,

    pub(super) address: Entity<InputState>,
    /// What the hub said the address is when it was last put in the field.
    address_shown: String,
    /// That is a board's title, not an address.
    address_titled: bool,
    /// The pane shows another browser and the field not yet its address.
    switched: bool,
    address_events: gpui::Subscription,
    /// A new tab was asked for: its address is what comes next.
    new_tab: bool,
    pub(super) focus: FocusHandle,
    focus_watch: Option<[gpui::Subscription; 2]>,

    /// The page's room in the window.
    pub(super) room: gpui::Bounds<Pixels>,
    pub(super) pressed: Option<Button>,
    /// Where the pointer last was on the page, for the input method's list.
    pub(super) pointer: (f32, f32),
    pub(super) composing: Option<String>,

    pub(super) picking: super::pick::Picking,
    /// Tells the answers wanted now from those asked for before.
    pub(super) pick_turn: u64,
    menu: bool,
    pub(super) shelf: Option<Shelf>,
}

impl BrowserPane {
    pub(super) fn new(
        workspace: WeakEntity<Workspace>,
        controller: Controller,
        feed: Arc<Feed>,
        session: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (address, address_events) = Self::address_field(window, cx);
        cx.on_release(|this: &mut Self, cx| {
            this.unwatch();
            if let Some(shot) = this.shot.take() {
                cx.retire_image(shot.image);
            }
            if let Some(shelf) = this.shelf.take() {
                shelf.release(cx);
            }
        })
        .detach();
        Self {
            workspace,
            controller,
            feed,
            session,
            place: Place::Docked,
            showing: false,
            state: BrowserState::default(),
            connected: false,
            linked: true,
            rest: None,
            sizes: HashMap::new(),
            asked: None,
            settle: None,
            frames: None,
            shot: None,
            unreadable: None,
            mark: None,
            address,
            address_shown: String::new(),
            address_titled: false,
            switched: false,
            address_events,
            new_tab: false,
            focus: cx.focus_handle(),
            focus_watch: None,
            room: Default::default(),
            pressed: None,
            pointer: (0., 0.),
            composing: None,
            picking: Default::default(),
            pick_turn: 0,
            menu: false,
            shelf: None,
        }
    }

    fn address_field(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<InputState>, gpui::Subscription) {
        let field =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search or enter an address"));
        let events = cx.subscribe_in(
            &field,
            window,
            |this: &mut Self, field, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let value = field.read(cx).value();
                    if this.address_titled && value == this.address_shown {
                        return;
                    }
                    if let Some(url) = address::resolve(&value) {
                        this.go(Go::Url(url), cx);
                        window.focus(&this.focus);
                        cx.notify();
                    }
                }
                // What was typed and not opened is not where the page is.
                InputEvent::Blur => {
                    this.address_shown = String::from("\0");
                    cx.notify();
                }
                _ => {}
            },
        );
        (field, events)
    }

    pub(in crate::ui) fn session(&self) -> &str {
        &self.session
    }

    pub(in crate::ui) fn showing(&self) -> bool {
        self.showing
    }

    pub(super) fn browser(&self) -> Option<&browser::Browser> {
        self.state.browser(&self.session)
    }

    /// The linked machine this browser runs on.
    pub(super) fn elsewhere(&self) -> Option<&str> {
        wks_native::topology::federation::host_of(&self.session)
    }

    /// The session does not run and has no page open, so it takes none.
    pub(super) fn at_rest<'a>(&self, ws: &'a Workspace) -> Option<&'a Session> {
        if self.browser().is_some_and(|b| b.open) {
            return None;
        }
        let mut sessions = ws.view.sessions.roster.iter();
        sessions.find(|s| s.id.as_str() == self.session && s.stopped())
    }

    /// No Chromium to run it, as far as this hub can tell.
    pub(super) fn unavailable(&self) -> bool {
        self.elsewhere().is_none() && self.state.available == Some(false)
    }

    pub(super) fn own(&self) -> bool {
        self.session == browser::OWN
    }

    pub(in crate::ui) fn page_has_focus(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    pub(super) fn holds_focus(&self, window: &Window, cx: &App) -> bool {
        self.page_has_focus(window) || self.address.focus_handle(cx).is_focused(window)
    }

    pub(super) fn command(&self, command: browser::Command) {
        let _ = self
            .controller
            .command(crate::ui::Command::Browser(command));
    }

    pub(super) fn go(&mut self, go: Go, cx: &mut Context<Self>) {
        self.shelf_away(cx);
        self.menu = false;
        if !self.linked {
            return;
        }
        self.new_tab = matches!(go, Go::NewTab(None));
        self.command(browser::Command::Navigate {
            session: self.session.clone(),
            go,
        });
    }

    // ── The lease and the frames ──────────────────────────────────────────

    fn unwatch(&mut self) {
        self.frames = None;
        self.settle = None;
        if self.asked.take().is_some() {
            self.command(browser::Command::Hide {
                session: self.session.clone(),
            });
        }
    }

    pub(super) fn set_showing(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.showing == on {
            return;
        }
        self.showing = on;
        if on {
            self.watch(window);
            self.follow_frames(cx);
        } else {
            self.release_buttons();
            self.stop_picking();
            self.unwatch();
        }
        cx.notify();
    }

    /// Another browser in the same pane.
    pub(super) fn show_session(
        &mut self,
        session: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let showing = self.showing;
        self.set_showing(false, window, cx);
        self.session = session;
        self.drop_shot(cx);
        self.shelf_away(cx);
        self.unreadable = None;
        self.mark = None;
        self.menu = false;
        self.stop_picking();
        self.composing = None;
        self.address_shown = String::from("\0");
        self.switched = true;
        self.notice_step(false);
        self.set_showing(showing, window, cx);
    }

    fn drop_shot(&mut self, cx: &mut Context<Self>) {
        if let Some(shot) = self.shot.take() {
            cx.retire_image(shot.image);
        }
    }

    pub(super) fn size(&self) -> PageSize {
        self.sizes
            .get(&self.session)
            .copied()
            .unwrap_or(if self.own() {
                PageSize::Fit
            } else {
                PageSize::AsIs
            })
    }

    fn room_css(&self) -> (f32, f32) {
        // The page is laid out in the window's own pixels, whatever the
        // interface zoom: a page has a zoom of its own.
        (self.room.size.width.into(), self.room.size.height.into())
    }

    /// Take or renew the lease, saying how large the page should be when
    /// that is this window's to say.
    fn watch(&mut self, window: &Window) {
        if !self.showing {
            return;
        }
        let size = self.size();
        // Fitted to a room not measured yet: the first paint measures it.
        if size == PageSize::Fit && self.room.size.width <= px(1.) {
            return;
        }
        let scale = window.scale_factor().clamp(1., 3.);
        let ask = (size.css(self.room_css()), (scale * 100.) as u32);
        if self.asked == Some(ask) {
            return;
        }
        let sent = self
            .controller
            .command(crate::ui::Command::Browser(browser::Command::Watch {
                session: self.session.clone(),
                size: ask.0,
                scale,
            }));
        if sent.is_ok() {
            self.asked = Some(ask);
        }
    }

    pub(super) fn measured(
        &mut self,
        room: gpui::Bounds<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let first = self.asked.is_none();
        let resized = self.room.size != room.size;
        self.room = room;
        if resized {
            // What was laid out for the room before (the toolbar, the
            // agent's pointer) is drawn again.
            let this = cx.entity();
            cx.defer(move |cx| this.update(cx, |_, cx| cx.notify()));
        } else if !first {
            return;
        }
        if first {
            self.watch(window);
            return;
        }
        if self.size() != PageSize::Fit {
            return;
        }
        let handle = window.window_handle();
        self.settle = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            let _ = handle.update(cx, |_, window, cx| {
                this.update(cx, |this, _| this.watch(window))
            });
        }));
    }

    pub(super) fn choose_size(
        &mut self,
        size: PageSize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sizes.insert(self.session.clone(), size);
        self.menu = false;
        // Chosen again means wanted again, whatever the agent did since.
        if let Some(asked) = &mut self.asked {
            asked.0 = None;
        }
        self.watch(window);
        cx.notify();
    }

    /// The newest frame, decoded off this thread, then the newest again:
    /// what arrived meanwhile and was replaced is never decoded.
    fn follow_frames(&mut self, cx: &mut Context<Self>) {
        let feed = self.feed.clone();
        let session = self.session.clone();
        self.frames = Some(cx.spawn(async move |this, cx| {
            loop {
                let raw = feed.next_frame(&session).await;
                let picture = cx
                    .background_executor()
                    .spawn(async move { raw.decode() })
                    .await;
                if this
                    .update(cx, |this, cx| {
                        // One that was on its way when the page was taken away.
                        if this.browser().is_none()
                            && this.state.refused.contains_key(&this.session)
                        {
                            return;
                        }
                        match picture.map(Shot::new) {
                            Ok(Some(shot)) => {
                                this.drop_shot(cx);
                                this.shot = Some(shot);
                                this.unreadable = None;
                            }
                            Ok(None) => {}
                            Err(error) => this.unreadable = Some(error.to_string()),
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    /// The hub's word, from the workspace. Redraws for what this pane shows.
    pub(super) fn sync(
        &mut self,
        view: &wks_native::controller::View,
        rest: Rest,
        cx: &mut Context<Self>,
    ) {
        let (state, connected) = (&view.browser, view.shell.connected);
        let linked = { self.elsewhere() }.is_none_or(|host| view.topology.peers.reachable(host));
        let old = &self.state;
        let changed = connected != self.connected
            || linked != self.linked
            || rest != self.rest
            || old.available != state.available
            || old.reason != state.reason
            || old.browser(&self.session) != state.browser(&self.session)
            || old.refused.get(&self.session) != state.refused.get(&self.session)
            || self.shelf.is_some()
                && (old.recordings != state.recordings
                    || old.recordings_error != state.recordings_error
                    || old.deleting != state.deleting);
        if !Arc::ptr_eq(&self.feed, &state.feed) {
            self.feed = state.feed.clone();
            if self.frames.is_some() {
                self.follow_frames(cx);
            }
        }
        self.connected = connected;
        self.linked = linked;
        self.rest = rest;
        self.state = state.clone();
        if !changed {
            return;
        }
        if self.browser().is_none_or(|b| !b.open) {
            self.drop_shot(cx);
            self.stop_picking();
        }
        self.notice_step(true);
        self.shelf_synced(cx);
        cx.notify();
    }

    fn notice_step(&mut self, fresh: bool) {
        let step = self
            .browser()
            .and_then(|b| b.step.as_ref())
            .map(|step| (step.at, step.point));
        if self.mark.map(|m| (m.at, m.point)) == step {
            return;
        }
        let now = Instant::now();
        self.mark = step.map(|(at, point)| Mark {
            at,
            point,
            // One that was there before is not news, and does not ripple.
            seen: if fresh && self.mark.is_some() {
                now
            } else {
                now.checked_sub(Duration::from_secs(60)).unwrap_or(now)
            },
        });
    }

    /// The user opened the pane. Their own page takes the keys; an agent's
    /// does not until they click it, so that looking disturbs nothing.
    pub(super) fn opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.browser().is_none_or(|b| !b.open) {
            self.address
                .update(cx, |address, cx| address.focus(window, cx));
        } else if self.own() {
            window.focus(&self.focus);
        }
    }

    /// Moved to another window: what watches a window starts over there.
    pub(super) fn set_place(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        self.place = place;
        (self.address, self.address_events) = Self::address_field(window, cx);
        self.address_shown = String::from("\0");
        self.focus_watch = None;
        self.menu = false;
        // Its field was the other window's.
        self.stop_picking();
        cx.notify();
    }

    /// Something for the workspace to do, in its own window, once this
    /// update is over.
    pub(super) fn workspace_call(
        &self,
        window: &mut Window,
        cx: &mut App,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        if self.place == Place::Docked {
            window.defer(cx, move |window, cx| {
                workspace.update(cx, |ws, cx| f(ws, window, cx))
            });
            return;
        }
        cx.defer(move |cx| {
            let Some(main) = workspace.read(cx).main_window else {
                return;
            };
            let _ = main.update(cx, |_, window, cx| {
                workspace.update(cx, |ws, cx| f(ws, window, cx))
            });
        });
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let popped = self.place == Place::Window;
        self.workspace_call(window, cx, move |ws, window, cx| {
            if popped {
                ws.close_browser_popout(cx);
                cx.notify();
            } else {
                ws.hide_browser(window, cx);
            }
        });
    }

    fn open_outside(&mut self, cx: &mut Context<Self>) {
        self.menu = false;
        if let Some(tab) = self.browser().and_then(|b| b.active_tab())
            && !address::shown(&tab.url).is_empty()
        {
            cx.open_url(&tab.url);
        }
        cx.notify();
    }

    pub(super) fn focus_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.address.update(cx, |address, cx| {
            address.focus(window, cx);
        });
        cx.notify();
    }

    // ── Drawing ───────────────────────────────────────────────────────────

    /// The field says where the page is, unless the user is typing in it. A
    /// board goes by its title until the field is in use, and says that it is
    /// one: what a page calls itself must not read as an address.
    fn follow_address(
        &mut self,
        ws: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focused = self.address.focus_handle(cx).is_focused(window);
        let tab = self.browser().and_then(|b| b.active_tab());
        let url = tab
            .map(|tab| address::shown(&tab.url).to_owned())
            .unwrap_or_default();
        let title = tab
            .filter(|tab| !focused && ws.read(cx).is_board(&tab.url))
            .map(|tab| tab.title.trim())
            .filter(|title| !title.is_empty())
            .map(|title| format!("Board: {title}"));
        let titled = std::mem::replace(&mut self.address_titled, title.is_some());
        let url = title.unwrap_or(url);
        if self.new_tab && url.is_empty() {
            self.new_tab = false;
            let field = self.address.clone();
            window.defer(cx, move |window, cx| {
                field.update(cx, |field, cx| field.focus(window, cx));
            });
        }
        // Another browser's address goes even with the cursor in it, and an
        // empty field gives way to the first page.
        let untouched = self.switched
            || (self.address_shown.is_empty() && self.address.read(cx).value().is_empty())
            || (titled && self.address.read(cx).value() == self.address_shown);
        let typing = !untouched && focused;
        if url == self.address_shown || typing {
            return;
        }
        self.switched = false;
        self.address_shown = url.clone();
        let field = self.address.clone();
        // Not while this frame is drawn: the field asks for another.
        window.defer(cx, move |window, cx| {
            field.update(cx, |field, cx| field.set_value(url, window, cx));
        });
    }

    fn toolbar(&self, ws: &Workspace, roomy: bool, cx: &Context<Self>) -> Div {
        let p = ws.palette();
        let state = self.browser();
        let can = self.connected && self.linked && !self.unavailable();
        let may = can && self.at_rest(ws).is_none();
        // Its recordings stay there, and its addresses may mean another
        // server on this machine.
        let here = self.elsewhere().is_none();
        let open = may && state.is_some_and(|b| b.open);
        let act = |id: &'static str, label, icon: Icon, enabled: bool, go: Go| {
            ws.icon_button(id, label, icon, enabled)
                .debug_selector(move || id.into())
                .when(enabled, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| this.go(go.clone(), cx)))
                })
        };
        let has_page = state
            .and_then(|b| b.active_tab())
            .is_some_and(|tab| here && !address::shown(&tab.url).is_empty());
        // Those of a session that has ended too.
        let recordings = can && here;
        let menu = if roomy { may } else { can };
        let shelf = self.shelf.is_some();
        div()
            .debug_selector(|| "browser-toolbar".into())
            .flex_shrink_0()
            .h(px(40.))
            .px_1()
            .flex()
            .items_center()
            .gap(px(2.))
            .border_b_1()
            .border_color(rgb(p.border))
            .child(act(
                "browser-back",
                "Back",
                IconName::ArrowLeft.into(),
                open && state.is_some_and(|b| b.can_go_back),
                Go::Back,
            ))
            .child(act(
                "browser-forward",
                "Forward",
                IconName::ArrowRight.into(),
                open && state.is_some_and(|b| b.can_go_forward),
                Go::Forward,
            ))
            .child(act(
                "browser-reload",
                "Reload",
                icon(ROTATE),
                open && has_page,
                Go::Reload,
            ))
            .child(
                div()
                    .debug_selector(|| "browser-address".into())
                    .flex_1()
                    .min_w_0()
                    .px_1()
                    // Heard by the field already: left alone, the key would
                    // go on and be typed into it.
                    .on_action(|_: &gpui_component::input::Enter, _, _| {})
                    .child(Input::new(&self.address).small().disabled(!may)),
            )
            .child(self.pick_button(ws, open && !shelf, cx))
            .child(act(
                "browser-new-tab",
                "New tab",
                IconName::Plus.into(),
                open,
                Go::NewTab(None),
            ))
            .when(roomy, |d| {
                d.child(
                    ws.icon_button(
                        "browser-open-outside",
                        "Open in browser",
                        IconName::ExternalLink,
                        has_page,
                    )
                    .debug_selector(|| "browser-open-outside".into())
                    .when(has_page, |d| {
                        d.on_click(cx.listener(|this, _, _, cx| this.open_outside(cx)))
                    }),
                )
                .child(
                    ws.icon_button(
                        "browser-recordings",
                        "Recordings",
                        icon(RECORDINGS),
                        recordings,
                    )
                    .debug_selector(|| "browser-recordings".into())
                    .when(shelf, |d| d.text_color(rgb(p.accent)))
                    .when(recordings, |d| {
                        d.on_click(cx.listener(|this, _, _, cx| this.toggle_shelf(cx)))
                    }),
                )
            })
            .child(
                ws.icon_button(
                    "browser-menu",
                    if roomy { "Page size" } else { "More" },
                    icon(if roomy { PAGE_SIZE } else { ELLIPSIS }),
                    menu,
                )
                .debug_selector(|| "browser-menu".into())
                .when(self.menu, |d| d.text_color(rgb(p.accent)))
                .when(menu, |d| {
                    d.on_click(cx.listener(|this, _, _, cx| {
                        this.menu = !this.menu;
                        cx.notify();
                    }))
                }),
            )
            .child(match self.place {
                Place::Docked => ws
                    .icon_button(
                        "browser-popout",
                        "Open in a separate window",
                        IconName::Maximize,
                        true,
                    )
                    .debug_selector(|| "browser-popout".into())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.workspace_call(window, cx, |ws, window, cx| {
                            ws.pop_out_browser(window, cx)
                        })
                    })),
                Place::Window => ws
                    .icon_button(
                        "browser-dock",
                        "Dock beside the chat",
                        IconName::PanelRight,
                        true,
                    )
                    .debug_selector(|| "browser-dock".into())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.workspace_call(window, cx, |ws, window, cx| {
                            ws.dock_browser(window, cx)
                        })
                    })),
            })
            .child(
                ws.icon_button(
                    "browser-close",
                    "Close pane (Ctrl+Shift+B)",
                    IconName::Close,
                    true,
                )
                .debug_selector(|| "browser-close".into())
                .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
            )
    }

    fn tabs(&self, ws: &Workspace, cx: &Context<Self>) -> Option<Stateful<Div>> {
        let state = self.browser().filter(|b| b.tabs.len() > 1)?;
        let p = ws.palette();
        let active = state.active_tab().map(|tab| tab.id.clone());
        Some(
            div()
                .id("browser-tabs")
                .debug_selector(|| "browser-tabs".into())
                .flex_shrink_0()
                .h(px(34.))
                .px_2()
                .flex()
                .items_center()
                .gap_1()
                .overflow_x_scroll()
                .border_b_1()
                .border_color(rgb(p.border))
                .children(state.tabs.iter().enumerate().map(|(ix, tab)| {
                    let on = active.as_deref() == Some(&tab.id);
                    let (id, closing) = (tab.id.clone(), tab.id.clone());
                    let name = tab.name().to_owned();
                    let tip = SharedString::from(name.clone());
                    chrome::interactive_control(div().id(("browser-tab", ix)), p, true)
                        .debug_selector(move || format!("browser-tab-{ix}"))
                        .group("browser-tab")
                        .h(px(control::HEIGHT_SM))
                        .max_w(px(180.))
                        .min_w(px(72.))
                        .flex_shrink_0()
                        .pl_2()
                        .pr_1()
                        .flex()
                        .items_center()
                        .gap_1()
                        .rounded(px(p.control_radius))
                        .text_size(px(scale::META))
                        .text_color(rgb(if on { p.text } else { p.muted }))
                        .when(on, |d| d.bg(rgb(p.selected)))
                        .hover(|s| s.bg(rgb(p.selected)))
                        .child(div().flex_1().min_w_0().truncate().child(name))
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.go(Go::Tab(id.clone()), cx);
                        }))
                        .child(
                            ws.icon_button(
                                SharedString::from(format!("browser-tab-close-{ix}")),
                                "Close tab",
                                IconName::Close,
                                true,
                            )
                            .debug_selector(move || format!("browser-tab-close-{ix}"))
                            .size(px(control::HEIGHT_XS))
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.go(Go::CloseTab(closing.clone()), cx);
                                },
                            )),
                        )
                })),
        )
    }

    /// Who acts on the page, and what the agent did last, in words.
    fn strip(&self, ws: &Workspace) -> Option<Div> {
        let state = self.browser().filter(|b| b.open)?;
        let p = ws.palette();
        // The agent's last step says nothing about what the user is doing.
        let step = (state.driver != Driver::User && self.linked)
            .then(|| state.step.as_ref().map(|step| step.words()))
            .flatten();
        let (color, who) = match state.driver {
            _ if !self.linked => (p.disabled, "Not connected"),
            Driver::Agent => (p.busy, "Agent is driving"),
            Driver::User if !self.own() => (p.accent, "Driven by hand"),
            // Nothing to say about the user's own browser at rest.
            _ if self.own() => return None,
            _ => (p.disabled, "Agent’s browser"),
        };
        Some(
            div()
                .debug_selector(|| "browser-strip".into())
                .flex_shrink_0()
                .min_h(px(control::HEIGHT_SM))
                .px_3()
                .flex()
                .items_center()
                .gap_2()
                .border_b_1()
                .border_color(rgb(p.border))
                .text_size(px(scale::META))
                .child(
                    div()
                        .flex_shrink_0()
                        .size(px(7.))
                        .rounded_full()
                        .bg(rgb(color)),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.text))
                        .child(who),
                )
                .children(self.elsewhere().map(|host| {
                    div()
                        .debug_selector(|| "browser-machine".into())
                        .flex_shrink_0()
                        .text_color(rgb(p.muted))
                        .child(format!("On {host}"))
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(p.muted))
                        .children(step.map(|step| {
                            div()
                                .debug_selector(|| "browser-step".into())
                                .truncate()
                                .child(step)
                        })),
                )
                .when(state.recording.is_some(), |d| {
                    let paused = state.recording_paused;
                    d.child(
                        div()
                            .debug_selector(move || {
                                if paused {
                                    "browser-recording-paused".into()
                                } else {
                                    "browser-recording".into()
                                }
                            })
                            .flex_shrink_0()
                            .text_size(px(scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(if paused {
                                "Recording paused"
                            } else {
                                "Recording"
                            }),
                    )
                }),
        )
    }

    fn menu(&self, ws: &Workspace, roomy: bool, cx: &Context<Self>) -> Option<AnyElement> {
        if !self.menu {
            return None;
        }
        let p = ws.palette();
        let state = self.browser();
        let open = state.is_some_and(|b| b.open);
        let here = self.elsewhere().is_none();
        let viewport = state.and_then(|b| b.viewport);
        let chosen = match self.size() {
            // Whatever the agent laid it out at, when it is one of these.
            PageSize::AsIs => match viewport {
                Some((1280., 800.)) => PageSize::Desktop,
                Some((390., 844.)) => PageSize::Phone,
                _ => PageSize::AsIs,
            },
            size => size,
        };
        let row = |id: &'static str, label: &'static str, on: bool, enabled: bool| {
            chrome::interactive_control(div().id(id), p, enabled)
                .debug_selector(move || id.into())
                .px_2()
                .py_1()
                .flex()
                .items_center()
                .gap_2()
                .rounded(px(p.control_radius))
                .text_size(px(scale::META))
                .text_color(rgb(if enabled { p.text } else { p.disabled }))
                .when(enabled, |d| d.hover(|s| s.bg(rgb(p.selected))))
                .child(div().w(px(icon_size::MD)).when(on, |d| {
                    d.child(Icon::new(IconName::Check).size(px(icon_size::SM)))
                }))
                .child(label)
        };
        let line = || div().my_1().h(px(1.)).bg(rgb(p.border));
        let close = cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| {
            this.menu = false;
            cx.notify();
        });
        Some(
            gpui::deferred(
                chrome::card(p)
                    .id("browser-menu-list")
                    .debug_selector(|| "browser-menu-list".into())
                    .absolute()
                    .top(px(38.))
                    .right(px(8.))
                    .w(px(212.))
                    .p_1()
                    .shadow(chrome::floating_shadow(p))
                    .occlude()
                    .on_mouse_down_out(close)
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .text_size(px(scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(match viewport {
                                Some((w, h)) if open => format!("Page size: {w:.0} × {h:.0}"),
                                _ => "Page size".to_owned(),
                            }),
                    )
                    .children(PageSize::CHOICES.map(|(size, id, label)| {
                        row(id, label, chosen == size, true).on_click(cx.listener(
                            move |this, _, window, cx| this.choose_size(size, window, cx),
                        ))
                    }))
                    .when(!roomy, |d| {
                        d.child(line())
                            .child(
                                row(
                                    "browser-open-outside",
                                    "Open in browser",
                                    false,
                                    open && here,
                                )
                                .when(open && here, |d| {
                                    d.on_click(cx.listener(|this, _, _, cx| this.open_outside(cx)))
                                }),
                            )
                            .child(
                                row(
                                    "browser-recordings",
                                    "Recordings",
                                    self.shelf.is_some(),
                                    here,
                                )
                                .when(here, |d| {
                                    d.on_click(cx.listener(|this, _, _, cx| this.toggle_shelf(cx)))
                                }),
                            )
                    })
                    .child(line())
                    .child(
                        row("browser-end", "End this browser", false, open && here).when(
                            open && here,
                            |d| {
                                d.tooltip(|window, cx| {
                                    Tooltip::new("Closes its tabs and forgets its cookies")
                                        .build(window, cx)
                                })
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.menu = false;
                                        this.command(browser::Command::End {
                                            session: this.session.clone(),
                                        });
                                        cx.notify();
                                    },
                                ))
                            },
                        ),
                    ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    pub(super) fn close_menu(&mut self) {
        self.menu = false;
    }

    /// Buttons held when the pane goes are let go, so the page is not left
    /// dragging.
    fn release_buttons(&mut self) {
        if let Some(button) = self.pressed.take() {
            let (x, y) = self.pointer;
            self.send(input::Input::Mouse {
                kind: input::MouseKind::Up,
                x,
                y,
                button: Some(button),
                clicks: 1,
                modifiers: 0,
            });
        }
    }

    /// Nothing is kept for a page that cannot be reached now.
    pub(super) fn send(&self, event: input::Input) -> bool {
        self.connected
            && self.linked
            && browser::send_input(&self.controller, &self.feed, &self.session, event)
    }
}

impl Render for BrowserPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(workspace) = self.workspace.upgrade() else {
            return div().into_any_element();
        };
        if self.focus_watch.is_none() {
            self.focus_watch = Some([
                cx.on_focus(&self.focus, window, |_, _, cx| cx.notify()),
                cx.on_blur(&self.focus, window, |this, _, cx| {
                    this.composing = None;
                    this.release_buttons();
                    cx.notify()
                }),
            ]);
        }
        self.follow_address(&workspace, window, cx);
        let width = if self.room.size.width > px(1.) {
            unzoom(self.room.size.width)
        } else {
            0.
        };
        let roomy = width >= ROOMY;
        let body = if self.shelf.is_some() {
            self.render_shelf(&workspace, window, cx)
        } else {
            self.render_page(&workspace, window, cx)
        };
        let ws = workspace.read(cx);
        let p = ws.palette();
        let room = cx.entity().downgrade();
        div()
            .id("browser-pane")
            .debug_selector(|| "browser-pane".into())
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(p.surface))
            .text_color(rgb(p.text))
            .when(self.place == Place::Docked, |d| {
                d.rounded(px(p.panel_radius))
                    .border_1()
                    .border_color(rgb(p.border))
            })
            .child(self.toolbar(ws, roomy, cx))
            .children(self.tabs(ws, cx))
            .when(self.shelf.is_none(), |d| d.children(self.strip(ws)))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    // Measured here, whatever is shown: the page's size must
                    // not follow the player's.
                    .child(
                        canvas(
                            move |bounds, window, cx| {
                                let _ =
                                    room.update(cx, |this, cx| this.measured(bounds, window, cx));
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    )
                    .child(body),
            )
            .children(self.menu(ws, roomy, cx))
            .into_any_element()
    }
}
