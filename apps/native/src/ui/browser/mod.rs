//! The browser pane in the window: the hub's built-in browser beside the
//! conversation, in its place, or in a window of its own
//! (`docs/architecture/browser.md`).
//!
//! `card` is the chat's word on a run, `pane` is the pane itself, `page` the live page and the user's input to
//! it, `pick` pointing at an element for the agent, `recordings` the list and the player. This file is what the
//! workspace does with them: open, follow the selected session, pop out,
//! tell the user about a site the agent waits on.
mod card;
mod page;
mod pane;
mod pick;
mod recordings;

use std::collections::{HashMap, HashSet};

use gpui::{AnyElement, Keystroke, Pixels, WindowHandle};
use gpui_component::{Icon, IconName, Root, tooltip::Tooltip};
use wks_native::browser::{self, Driver};

use self::pane::{BrowserPane, Place};
use super::*;
use crate::ui::{
    features::{Alert, AlertTarget},
    portrait::Dock,
};
use wks_native::kernel::SessionId;
use wks_native::sessions::session::AlertKind;

pub(in crate::ui) const ROTATE: &str = "lucide/rotate-cw.svg";
pub(in crate::ui) const PLAY: &str = "lucide/play.svg";
pub(in crate::ui) const PAUSE: &str = "lucide/pause.svg";
pub(in crate::ui) const PAGE_SIZE: &str = "lucide/monitor-smartphone.svg";
pub(in crate::ui) const TRASH: &str = "lucide/trash-2.svg";
pub(in crate::ui) const ELLIPSIS: &str = "lucide/ellipsis.svg";
pub(in crate::ui) const POINTER: &str = "lucide/mouse-pointer-2.svg";
pub(in crate::ui) const PICK: &str = "lucide/square-dashed-mouse-pointer.svg";
pub(in crate::ui) const RECORDINGS: &str = "lucide/history.svg";

pub(in crate::ui) fn icon(path: &'static str) -> Icon {
    Icon::empty().path(path)
}

/// The popped-out browsers of a window's chats.
pub(in crate::ui) type Windows =
    std::rc::Rc<std::cell::RefCell<Vec<(WindowHandle<Root>, gpui::WeakEntity<BrowserPane>)>>>;

#[derive(Default)]
pub(in crate::ui) struct BrowserUi {
    pub open: bool,
    /// The user asked for their own browser while a session is selected;
    /// choosing another session ends that.
    own_over: Option<Option<wks_native::kernel::SessionId>>,
    pane: Option<Entity<BrowserPane>>,
    popout: Option<(WindowHandle<Root>, Entity<BrowserPane>)>,
    /// Those of every chat in the window: a browser is in one place.
    pub windows: Windows,
    /// Where the window keeps room for the pane, as last painted. The
    /// workspace draws the pane over it, so a frame redraws the pane alone.
    slot: Option<gpui::Bounds<Pixels>>,
    /// Alerts on screen about a site, by session and ask; dropping one
    /// takes the alert back.
    alerts: HashMap<(String, String), async_channel::Sender<()>>,
    /// Settings' Chromium path field, and the hub's value it was last given.
    pub path: Option<(Entity<gpui_component::input::InputState>, String)>,
    /// Asks already announced.
    announced: HashSet<(String, String)>,
    /// The chat's cards for browser runs.
    cards: card::Cards,
}

impl Workspace {
    /// Whose browser the docked pane shows: the selected session's, or the
    /// user's own.
    pub(in crate::ui) fn browser_session(&self) -> String {
        let selected = &self.view.sessions.selected;
        match (&self.browser.own_over, selected) {
            (Some(over), _) if over == selected => browser::OWN.to_owned(),
            (_, Some(id)) => id.to_string(),
            (_, None) => browser::OWN.to_owned(),
        }
    }

    /// The docked pane has a place in the window now.
    pub(in crate::ui) fn browser_showing(&self) -> bool {
        self.browser.open
            && self.on_screen
            && !self.resting
            && !self.new_session
            && self.screen == Screen::Conversation
            && !self.viewer_in_slot()
    }

    /// `session`'s browser in a window of its own, whichever chat opened it.
    fn popped_browser(
        &self,
        session: &str,
        cx: &App,
    ) -> Option<(WindowHandle<Root>, Entity<BrowserPane>)> {
        let windows = self.browser.windows.borrow();
        let mut open = windows
            .iter()
            .filter_map(|(handle, pane)| Some((*handle, pane.upgrade()?)));
        open.find(|(_, pane)| pane.read(cx).session() == session)
    }

    fn browser_popped_out(&self, session: &str, cx: &App) -> bool {
        self.popped_browser(session, cx).is_some()
    }

    /// The popped-out browser of this chat, which has its window no more.
    fn take_popout(&mut self) -> Option<(WindowHandle<Root>, Entity<BrowserPane>)> {
        let popout = self.browser.popout.take()?;
        let id = popout.0.window_id();
        let mut windows = self.browser.windows.borrow_mut();
        windows.retain(|(handle, _)| handle.window_id() != id);
        Some(popout)
    }

    /// A pane, docked or in its window, shows `session`'s browser.
    fn browser_on_screen(&self, session: &str, cx: &App) -> bool {
        (self.browser_showing() && self.browser_session() == session)
            || self.browser_popped_out(session, cx)
    }

    pub(in crate::ui) fn toggle_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.browser_showing() {
            self.hide_browser(window, cx);
        } else {
            self.show_browser(window, cx);
        }
    }

    pub(in crate::ui) fn show_own_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.browser.own_over = Some(self.view.sessions.selected.clone());
        self.show_browser(window, cx);
    }

    pub(in crate::ui) fn show_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.browser_session();
        if let Some((handle, _)) = self.popped_browser(&session, cx) {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            return;
        }
        // One panel at a time: the editor gives up the slot first (it asks
        // about unsaved edits, and keeps it if the user keeps editing).
        if self.viewer_in_slot() {
            self.close_file_viewer(window, cx);
            if self.viewer_in_slot() {
                return;
            }
        }
        if self.tasks.open {
            self.close_tasks(cx);
        }
        self.browser.open = true;
        self.panel.asked += 1;
        if self.new_session || self.screen != Screen::Conversation {
            self.show_screen(Screen::Conversation, window, cx);
        }
        self.follow_browser(window, cx);
        if let Some(pane) = self.browser.pane.clone() {
            pane.update(cx, |pane, cx| pane.opened(window, cx));
        }
        cx.notify();
    }

    /// The docked pane goes; the browser itself stays as it is.
    pub(in crate::ui) fn hide_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self
            .browser
            .pane
            .as_ref()
            .is_some_and(|pane| pane.read(cx).holds_focus(window, cx));
        self.browser.open = false;
        self.browser.slot = None;
        self.browser.pane = None;
        if focused {
            self.focus_editor(window, cx);
        }
        cx.notify();
    }

    /// Open `url` in the pane: in the selected session's browser, else in
    /// the user's own.
    pub(in crate::ui) fn open_in_browser_pane(
        &mut self,
        url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_remote() {
            self.browser.own_over = Some(self.view.sessions.selected.clone());
        }
        self.show_browser(window, cx);
        let session = self.browser_session();
        if self.browser_on_screen(&session, cx) {
            self.command(
                Command::Browser(browser::Command::Navigate {
                    session,
                    go: browser::Go::Url(url.to_owned()),
                }),
                cx,
            );
        }
    }

    /// Open `url` in the user's own browser, whichever session is selected.
    pub(in crate::ui) fn open_in_own_browser(
        &mut self,
        url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.browser.own_over = Some(self.view.sessions.selected.clone());
        self.open_in_browser_pane(url, window, cx);
    }

    /// Go to `session` and open `url` in its browser, wherever its chat is.
    pub(in crate::ui) fn open_in_session_browser(
        &mut self,
        session: SessionId,
        url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pinned = self.requested_session.as_ref();
        if pinned.is_some_and(|pinned| pinned.as_str() != session.as_str()) {
            // This window goes to no other session.
            self.open_in_own_browser(url, window, cx);
            return;
        }
        let id = session.to_string();
        let navigate = Command::Browser(browser::Command::Navigate {
            session: id.clone(),
            go: self.beside_open_page(&id, url.to_owned()),
        });
        self.show_screen(Screen::Conversation, window, cx);
        self.unhide_session(Some(&session));
        self.go_to_session(session, window, cx);
        if let Some((handle, _)) = self.popped_browser(&id, cx) {
            self.command(navigate, cx);
            // After its chat's own window, which comes forward the same way.
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
            });
            return;
        }
        self.with_chat_in_use(window, cx, move |chat, window, cx| {
            chat.browser.own_over = None;
            if !chat.view.is_selected(&id) {
                // The pane follows once the chat has changed session.
                chat.ask_for_browser(cx);
            } else {
                chat.show_browser(window, cx);
                // Unsaved edits kept the place. (Not whether the pane is on
                // screen: a split's chats are only once it is drawn again.)
                if chat.viewer_in_slot() {
                    return;
                }
            }
            chat.command(navigate, cx);
        });
    }

    /// Open `url` in `session`'s browser without losing the page it is on.
    pub(in crate::ui) fn beside_open_page(&self, session: &str, url: String) -> browser::Go {
        let on = { self.view.browser.browser(session) }
            .and_then(|on| on.tabs.iter().find(|tab| tab.active))
            .map(|tab| tab.url.as_str());
        match on {
            Some(at)
                if !(at.is_empty()
                    || at == "about:blank"
                    || crate::ui::shell::boards::same_place(at, &url)) =>
            {
                browser::Go::NewTab(Some(url))
            }
            _ => browser::Go::Url(url),
        }
    }

    /// The pane opens on whichever session this chat goes to.
    fn ask_for_browser(&mut self, cx: &mut Context<Self>) {
        if self.tasks.open {
            self.close_tasks(cx);
        }
        self.browser.open = true;
        self.panel.asked += 1;
        cx.notify();
    }

    /// Keep the docked pane on the browser it should show, and its lease
    /// only while it is on screen. Runs with every redraw of the workspace,
    /// which every change of screen, panel and selection causes.
    pub(in crate::ui) fn follow_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.browser.own_over.is_some()
            && self.browser.own_over.as_ref() != Some(&self.view.sessions.selected)
        {
            self.browser.own_over = None;
        }
        self.follow_cards(cx);
        let session = self.browser_session();
        if !self.browser_showing() || self.browser_popped_out(&session, cx) {
            // Its lease ends with the pane; what it was set to is kept.
            if let Some(pane) = &self.browser.pane
                && pane.read(cx).showing()
            {
                pane.update(cx, |pane, cx| pane.set_showing(false, window, cx));
            }
            return;
        }
        let pane = match &self.browser.pane {
            Some(pane) => pane.clone(),
            None => {
                let workspace = cx.entity().downgrade();
                let controller = self.controller.clone();
                let feed = self.view.browser.feed.clone();
                let pane = cx.new(|cx| {
                    BrowserPane::new(workspace, controller, feed, session.clone(), window, cx)
                });
                self.browser.pane = Some(pane.clone());
                let rest = self.browser_rest(&session);
                pane.update(cx, |pane, cx| pane.sync(&self.view, rest, cx));
                pane
            }
        };
        if pane.read(cx).session() != session {
            pane.update(cx, |pane, cx| pane.show_session(session, window, cx));
        }
        if !pane.read(cx).showing() {
            pane.update(cx, |pane, cx| pane.set_showing(true, window, cx));
        }
    }

    /// After each view update: the panes follow what the hub said, and the
    /// user hears about a site an agent waits on.
    pub(in crate::ui) fn sync_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.follow_browser(window, cx);
        self.sync_browser_panes(cx);
        if self.owns_window() {
            self.announce_site_asks(window, cx);
        }
    }

    /// What the pane of a stopped session says of it.
    fn browser_rest(&self, session: &str) -> pane::Rest {
        let mut roster = self.view.sessions.roster.iter();
        let session = roster.find(|s| s.id.as_str() == session && s.stopped())?;
        let there = self.no_work_there(session).map(str::to_owned);
        Some((self.paused(session), there))
    }

    /// Also when the palette or text size changed.
    pub(in crate::ui) fn sync_browser_panes(&mut self, cx: &mut Context<Self>) {
        let view = self.view.clone();
        let docked = self.browser.pane.clone();
        let popped = self.browser.popout.as_ref().map(|(_, pane)| pane.clone());
        for pane in docked.into_iter().chain(popped) {
            let rest = self.browser_rest(pane.read(cx).session());
            pane.update(cx, |pane, cx| pane.sync(&view, rest, cx));
        }
    }

    pub(in crate::ui) fn refresh_browsers(&self, cx: &mut App) {
        if let Some(pane) = &self.browser.pane {
            pane.update(cx, |_, cx| cx.notify());
        }
        if let Some((window, _)) = &self.browser.popout {
            let _ = window.update(cx, |_, window, _| window.refresh());
        }
    }

    fn announce_site_asks(&mut self, window: &Window, cx: &mut Context<Self>) {
        let mut waiting = HashSet::new();
        let mut alerts = Vec::new();
        let beside = self.chats_on_screen();
        let mut shown = HashSet::new();
        let in_front = self.chat_window_in_front(cx);
        shown.extend(in_front.clone());
        for session in self.view.browser.browsers.keys() {
            if self.browser_on_screen(session, cx) || { beside.iter() }
                .any(|chat| chat.read(cx).browser_on_screen(session, cx))
            {
                shown.insert(session.clone());
            }
        }
        for (session, state) in &self.view.browser.browsers {
            for ask in &state.asks {
                let key = (session.clone(), ask.id.clone());
                waiting.insert(key.clone());
                if !self.browser.announced.insert(key.clone())
                    || !self.alerts(AlertKind::Requests, session)
                    || ((window.is_window_active() || in_front.as_ref() == Some(session))
                        && shown.contains(session))
                {
                    continue;
                }
                let name = self
                    .view
                    .sessions
                    .roster
                    .iter()
                    .find(|s| s.id.as_str() == session)
                    .map_or_else(|| "Your browser".to_owned(), |s| self.session_title(s));
                let (open, settled) = async_channel::bounded(1);
                self.browser.alerts.insert(key, open);
                alerts.push(Alert {
                    title: page::ask_title(session, ask),
                    body: name,
                    opens: AlertTarget::Browser(session.clone()),
                    settled: Some(settled),
                    sound: self.settings.alert_sound,
                });
            }
        }
        // An offline view is only the last one seen.
        if self.view.shell.connected {
            self.browser.announced.retain(|key| waiting.contains(key));
            self.browser.alerts.retain(|key, _| waiting.contains(key));
        }
        if !alerts.is_empty() {
            features::post_attention_alerts(alerts, self.extras.alert_clicks.clone(), cx);
        }
    }

    /// A clicked alert about a site: the pane on that session's browser.
    pub(in crate::ui) fn open_alerted_browser(
        &mut self,
        session: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if session == browser::OWN {
            window.activate_window();
            self.with_chat_in_use(window, cx, |chat, window, cx| {
                chat.show_own_browser(window, cx)
            });
            return;
        }
        self.open_alerted_session(session.clone(), window, cx);
        self.with_chat_in_use(window, cx, |chat, _, cx| chat.ask_for_browser(cx));
    }

    /// Keys typed at a focused page go to the page, ahead of every binding;
    /// `true` when it took the key.
    pub(in crate::ui) fn browser_keystroke(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.browser_showing() {
            return false;
        }
        let Some(pane) = self.browser.pane.clone() else {
            return false;
        };
        pane.read(cx).page_has_focus(window)
            && pane.update(cx, |pane, cx| pane.keystroke(keystroke, window, cx))
    }

    pub(in crate::ui) fn open_browser_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ask_window(window, cx, move |this, window, cx| {
            this.open_browser_settings(window, cx)
        }) {
            return;
        }
        self.enter_settings_section(settings::SettingsSection::Integrations, cx);
        self.show_screen(Screen::Settings, window, cx);
    }

    // ── Where the pane is drawn ───────────────────────────────────────────

    /// The room the docked pane is drawn in, beside or below the
    /// conversation. `None` when it takes the conversation's place.
    pub(in crate::ui) fn render_docked_browser(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.browser_showing() {
            return None;
        }
        let room = self.browser_room(cx);
        Some(match self.dock(window)? {
            Dock::Side(width) => div()
                .id("browser-slot")
                .debug_selector(|| "browser-slot".into())
                .h_full()
                .w(px(width))
                .flex_shrink_0()
                .py_2()
                .pr_2()
                .when(chrome::custom_caption(), |d| {
                    d.pt(px(chrome::CAPTION_HEIGHT + 4.))
                })
                .child(room)
                .into_any_element(),
            Dock::Below { height, .. } => self
                .dock_below_slot("browser-slot", height, room, cx)
                .into_any_element(),
        })
    }

    /// The pane stands where the conversation is.
    pub(in crate::ui) fn browser_in_place(&self, window: &Window) -> bool {
        self.browser_showing() && self.dock(window).is_none()
    }

    /// Too narrow for both: the pane stands where the conversation is until
    /// it is closed.
    pub(in crate::ui) fn render_browser_in_place(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.browser_in_place(window).then(|| {
            div()
                .id("browser-slot")
                .debug_selector(|| "browser-slot".into())
                .flex_1()
                .min_w_0()
                .h_full()
                .p_2()
                .when(chrome::custom_caption(), |d| {
                    d.pt(px(chrome::CAPTION_HEIGHT + 4.))
                })
                .child(self.browser_room(cx))
                .into_any_element()
        })
    }

    fn browser_room(&self, cx: &mut Context<Self>) -> Div {
        div().relative().size_full().child(chrome::measure(
            cx.entity().downgrade(),
            |this: &mut Self, bounds, _| {
                let moved = this.browser.slot != Some(bounds);
                this.browser.slot = Some(bounds);
                moved
            },
        ))
    }

    /// The docked pane, drawn by the workspace over the room kept for it.
    /// Cached: redrawing the workspace reuses it unless the pane itself
    /// changed, and a frame of the page redraws nothing else.
    pub(in crate::ui) fn render_browser_overlay(
        &self,
        origin: gpui::Point<Pixels>,
        cx: &App,
    ) -> Option<AnyElement> {
        let pane = self.browser.pane.as_ref()?;
        if !self.browser_showing() || !pane.read(cx).showing() {
            return None;
        }
        let slot = self.browser.slot?;
        Some(
            div()
                .absolute()
                .left(slot.origin.x - origin.x)
                .top(slot.origin.y - origin.y)
                .w(slot.size.width)
                .h(slot.size.height)
                .child(
                    gpui::AnyView::from(pane.clone())
                        .cached(gpui::StyleRefinement::default().size_full()),
                )
                .into_any_element(),
        )
    }

    // ── What says there is a browser ──────────────────────────────────────

    /// The title bar's quiet entry: this session has a browser open, and
    /// whether it waits on the user. It opens the pane; it never opens by
    /// itself.
    pub(in crate::ui) fn render_browser_chip(
        &self,
        session: &Session,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = self.view.browser.browser(session.id.as_str())?;
        let asks = !state.asks.is_empty();
        if !state.open && !asks || self.browser_on_screen(session.id.as_str(), cx) {
            return None;
        }
        let p = self.palette();
        let live = state.driver == Driver::Agent;
        let (label, tip, color) = if asks {
            (
                "Browser asks",
                "The agent wants to open a site and waits for your answer",
                p.warning,
            )
        } else if live {
            (
                "Browser",
                "The agent is using the browser. Watch it.",
                p.busy,
            )
        } else {
            ("Browser", "This session has a browser open", p.muted)
        };
        Some(
            chrome::interactive_control(div().id("title-browser"), p, true)
                .debug_selector(|| "title-browser".into())
                .flex_shrink_0()
                .px_2()
                .py(px(3.))
                .rounded_full()
                .flex()
                .items_center()
                .gap(px(5.))
                .text_size(px(scale::CAPTION))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(if asks { p.warning } else { p.muted }))
                .hover(|s| s.bg(rgb(p.selected)))
                .child(div().size(px(6.)).rounded_full().bg(rgb(if live || asks {
                    color
                } else {
                    p.disabled
                })))
                .child(label)
                .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.browser.own_over = None;
                    this.show_browser(window, cx)
                }))
                .into_any_element(),
        )
    }

    /// A session row's mark while its browser is used or waits on the user.
    pub(in crate::ui) fn sidebar_browser_mark(&self, session: &Session, ix: usize) -> Option<Div> {
        let state = self.view.browser.browser(session.id.as_str())?;
        let asks = !state.asks.is_empty();
        if !asks && state.driver != Driver::Agent {
            return None;
        }
        let p = self.palette();
        Some(
            div()
                .debug_selector(move || format!("sidebar-browser-{ix}"))
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(3.))
                .text_color(rgb(if asks { p.warning } else { p.muted }))
                .child(Icon::new(IconName::Globe).size(px(icon_size::XS)))
                .when(asks, |d| d.child("Site?")),
        )
    }

    // ── A window of its own ───────────────────────────────────────────────

    /// Move the docked browser into a window of its own. The pane goes with
    /// it as it is, so the page is not laid out again until the user sizes
    /// that window.
    pub(in crate::ui) fn pop_out_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.browser.pane.take() else {
            return;
        };
        self.close_browser_popout(cx);
        self.browser.open = false;
        self.browser.slot = None;
        self.focus_editor(window, cx);
        let session = pane.read(cx).session().to_owned();
        let title = self
            .view
            .sessions
            .roster
            .iter()
            .find(|s| s.id.as_str() == session)
            .map(|s| self.session_title(s));
        let workspace = cx.entity();
        let main = window.window_handle();
        pane.update(cx, |pane, _| pane.place = Place::Window);
        // After this update: the window's first render reads the workspace.
        cx.defer(move |cx| {
            let opened = open_browser_window(workspace.downgrade(), pane.clone(), title, cx);
            let _ = main.update(cx, |_, _, cx| {
                workspace.update(cx, |ws, cx| {
                    match opened {
                        Ok(handle) => {
                            let popped = (handle, pane.downgrade());
                            ws.browser.windows.borrow_mut().push(popped);
                            ws.browser.popout = Some((handle, pane));
                        }
                        Err(error) => {
                            ws.extras.notice = format!("Couldn’t open a browser window: {error}");
                            pane.update(cx, |pane, _| pane.place = Place::Docked);
                            ws.browser.pane = Some(pane);
                            ws.browser.open = true;
                        }
                    }
                    cx.notify();
                })
            });
        });
        cx.notify();
    }

    /// Bring a popped-out browser back beside its conversation.
    pub(in crate::ui) fn dock_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((handle, pane)) = self.take_popout() else {
            return;
        };
        let _ = handle.update(cx, |_, window, _| window.remove_window());
        let session = pane.read(cx).session().to_owned();
        let own = session == browser::OWN;
        let selected = self.view.is_selected(&session);
        // It goes beside its session, in whichever chat that is by now.
        if self.resting || self.in_split() && !own && !selected {
            window.activate_window();
            let show = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                if !own {
                    this.go_to_session(session.into(), window, cx);
                }
                this.with_chat_in_use(window, cx, |chat, window, cx| match own {
                    true => chat.show_own_browser(window, cx),
                    false => {
                        chat.browser.own_over = None;
                        chat.show_browser(window, cx)
                    }
                });
            };
            if self.owns_window() {
                show(self, window, cx);
            } else {
                self.ask_window(window, cx, show);
            }
            cx.notify();
            return;
        }
        pane.update(cx, |pane, cx| pane.set_place(Place::Docked, window, cx));
        if session == browser::OWN {
            self.browser.own_over = Some(self.view.sessions.selected.clone());
        } else {
            self.browser.own_over = None;
            if !self.view.is_selected(&session) {
                self.command(Command::Select(session.as_str().into()), cx);
            }
        }
        self.browser.pane = Some(pane);
        window.activate_window();
        self.show_browser(window, cx);
    }

    fn browser_window_closed(&mut self, id: gpui::WindowId, cx: &mut Context<Self>) {
        if self
            .browser
            .popout
            .as_ref()
            .is_some_and(|(handle, _)| handle.window_id() == id)
        {
            self.take_popout();
            cx.notify();
        }
    }

    pub(in crate::ui) fn browser_slot(&self) -> Option<gpui::Bounds<Pixels>> {
        self.browser.slot
    }

    pub(in crate::ui) fn browser_has_focus(&self, window: &Window, cx: &App) -> bool {
        let pane = self.browser.pane.as_ref();
        self.browser_showing() && pane.is_some_and(|pane| pane.read(cx).holds_focus(window, cx))
    }

    /// Off the screen: nothing is drawn, or read, for it.
    pub(in crate::ui) fn rest_browser(&mut self) {
        self.browser.pane = None;
        self.browser.slot = None;
    }

    /// Has a window of its own open.
    pub(in crate::ui) fn browser_in_window(&self) -> bool {
        self.browser.popout.is_some()
    }

    /// A popped-out browser goes with its owner.
    pub(in crate::ui) fn close_browser_popout(&mut self, cx: &mut App) {
        if let Some((handle, _)) = self.take_popout() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }
}

/// The root of a popped-out browser's window.
struct BrowserWindow {
    pane: Entity<BrowserPane>,
    _keys: gpui::Subscription,
}

impl Render for BrowserWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("browser-window")
            .debug_selector(|| "browser-window".into())
            .size_full()
            .font_family(gpui_component::Theme::global(cx).font_family.clone())
            .child(self.pane.clone())
    }
}

fn open_browser_window(
    workspace: gpui::WeakEntity<Workspace>,
    pane: Entity<BrowserPane>,
    title: Option<String>,
    cx: &mut App,
) -> anyhow::Result<WindowHandle<Root>> {
    let bounds = gpui::Bounds::centered(None, gpui::size(px(1080.), px(760.)), cx);
    let title = match title {
        Some(title) => format!("{title} — Browser — Workspacer"),
        None => "Browser — Workspacer".to_owned(),
    };
    cx.open_window(
        gpui::WindowOptions {
            window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
            window_min_size: Some(gpui::size(px(360.), px(280.))),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some(title.clone().into()),
                ..Default::default()
            }),
            app_id: Some("workspacer-native".into()),
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title(&title);
            window.set_app_id("workspacer-native");
            let own = window.window_handle();
            let typed = pane.clone();
            let keys = cx.intercept_keystrokes(move |event, window, cx| {
                if window.window_handle() == own
                    && typed.read(cx).page_has_focus(window)
                    && typed.update(cx, |pane, cx| pane.keystroke(&event.keystroke, window, cx))
                {
                    cx.stop_propagation();
                }
            });
            window.on_window_should_close(cx, move |window, cx| {
                let id = window.window_handle().window_id();
                let workspace = workspace.clone();
                cx.defer(move |cx| {
                    if let Some(workspace) = workspace.upgrade() {
                        workspace.update(cx, |ws, cx| ws.browser_window_closed(id, cx));
                    }
                });
                true
            });
            pane.update(cx, |pane, cx| {
                pane.set_place(Place::Window, window, cx);
                pane.set_showing(true, window, cx);
            });
            let root = cx.new(|_| BrowserWindow { pane, _keys: keys });
            cx.new(|cx| Root::new(root, window, cx))
        },
    )
}

#[cfg(all(test, feature = "ui-tests"))]
impl Workspace {
    pub(in crate::ui) fn browser_pane(&self) -> Option<Entity<BrowserPane>> {
        self.browser.pane.clone()
    }
    pub(in crate::ui) fn browser_popout(
        &self,
    ) -> Option<(WindowHandle<Root>, Entity<BrowserPane>)> {
        self.browser.popout.clone()
    }
}
