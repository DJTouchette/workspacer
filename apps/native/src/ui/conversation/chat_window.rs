//! A chat in a window of its own, for another monitor or workspace of the
//! desktop. It is a side chat ([`super::side_chat`]) that no split holds:
//! the main window's workspace owns it, and what it cannot do itself it asks
//! there. It is not opened again after a restart.
//!
//! A session is in one place. Going to it from the main window brings its
//! window forward; opening it beside another chat, or bringing it back,
//! closes that window.
use super::split::SideChat;
use super::*;
use crate::ui::shell::portrait::Dock;
use gpui::{WindowHandle, WindowId};
use gpui_component::Root;

const SENDING: &str = "This chat is still sending. Its window closes when that is done; close it \
                       again to close it now.";
const COMMENT: &str = "A review comment here is not saved yet. Its window closes when it is; close it \
                       again to close it now.";
const ELSEWHERE: &str = "That chat is open in a window of its own.";

pub(in crate::ui) struct ChatWindow {
    pub(super) handle: WindowHandle<Root>,
    /// It goes once what it sent is answered.
    closing: bool,
}

/// Do `act` where `chat` is drawn, once this update is over.
pub(in crate::ui) fn in_its_window(
    chat: &Entity<Workspace>,
    window: &Window,
    cx: &mut Context<Workspace>,
    act: impl FnOnce(&mut Window, &mut App) + 'static,
) {
    let chat = chat.read(cx);
    match chat.main_window.filter(|_| chat.home_window.is_some()) {
        Some(own) => cx.defer(move |cx| {
            let _ = own.update(cx, |_, window, cx| act(window, cx));
        }),
        None => window.defer(cx, act),
    }
}

impl Workspace {
    /// The main window, when this chat is not in it.
    pub(in crate::ui) fn main_from_own_window(&self) -> Option<gpui::AnyWindowHandle> {
        self.home_window
    }

    /// This chat has a window to itself.
    pub(in crate::ui) fn in_own_window(&self) -> bool {
        self.home_window.is_some()
    }

    fn window_side(&self, session: &str) -> Option<&SideChat> {
        let mut chats = self.split.chats.iter();
        chats.find(|side| side.window.is_some() && side.session == session)
    }

    pub(in crate::ui) fn chat_in_window(&self, session: &str) -> Option<&Entity<Workspace>> {
        self.window_side(session).map(|side| &side.chat)
    }

    /// Do `act` in the chat of `session`, in its own window.
    pub(in crate::ui) fn in_chat_window<R>(
        &self,
        session: &str,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> R,
    ) -> Option<R> {
        let side = self.window_side(session)?;
        let (handle, chat) = (side.window.as_ref()?.handle, side.chat.clone());
        let done = handle.update(cx, |_, window, cx| {
            chat.update(cx, |chat, cx| act(chat, window, cx))
        });
        done.ok()
    }

    /// The sessions that have windows of their own.
    pub(super) fn chats_in_windows(&self) -> Vec<String> {
        let chats = self.split.chats.iter().filter(|side| side.window.is_some());
        chats.map(|side| side.session.clone()).collect()
    }

    /// The session whose own window the user is in.
    pub(in crate::ui) fn chat_window_in_front(&self, cx: &App) -> Option<String> {
        let front = cx.active_window()?.window_id();
        let mut chats = self.split.chats.iter();
        let side = chats.find(|side| side.window.as_ref().is_some_and(|w| w.id() == front))?;
        Some(side.session.clone())
    }

    pub(in crate::ui) fn may_open_in_window(&self, session: &str) -> bool {
        self.owns_window()
            && self.requested_session.is_none()
            && !self.archived(session)
            && self.window_side(session).is_none()
    }

    /// Move `session` to a window of its own.
    pub(in crate::ui) fn open_in_window(
        &mut self,
        session: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.may_open_in_window(session) {
            self.raise_chat_window(session, cx);
            return;
        }
        let controller = match self.controller.beside(session.into()) {
            Ok(controller) => controller,
            Err(error) => {
                self.extras.notice = error.to_string();
                cx.notify();
                return;
            }
        };
        if !self.in_open_split(session)
            && self.session_in_use() == Some(session)
            && self.has_unsaved_edits(cx)
            && !self.viewer_popped_out()
            && self.next_but(session, cx).is_none()
        {
            // The main window would have nowhere to ask about them.
            self.extras.notice = "Save or discard the edits of the open file first.".into();
            cx.notify();
            return;
        }
        // What is typed goes along, by the store.
        self.put_draft_away(cx);
        if self.in_open_split(session) {
            self.close_in_split(session, window, cx);
        } else if self.session_in_use() == Some(session) {
            self.go_to_another(session, window, cx);
        }
        let title = self.window_title(session);
        let (owner, shared, demo) = (cx.entity(), self.shared(), self.demo);
        let (main, session) = (window.window_handle(), session.to_owned());
        // After this update: the new chat reads this workspace.
        cx.defer(move |cx| {
            let mut made = None;
            let opened = open_window(&title, cx, |window, cx| {
                let chat = cx.new(|cx| {
                    let mut chat =
                        Self::new_side_chat(&owner, shared, controller, demo, window, cx);
                    chat.home_window = Some(main);
                    // What its connection opens on, before it has said anything.
                    Arc::make_mut(&mut chat.view).sessions.selected = Some(session.as_str().into());
                    chat.take_draft(window, cx);
                    chat.composer
                        .update(cx, |input, cx| input.focus(window, cx));
                    chat
                });
                close_with_care(owner.downgrade(), window, cx);
                made = Some(chat.clone());
                chat
            });
            let _ = main.update(cx, |_, window, cx| {
                owner.update(cx, |this, cx| {
                    match (opened, made) {
                        (Ok(handle), Some(chat)) => {
                            this.adopt_side_chat(&chat, cx);
                            let own = ChatWindow {
                                handle,
                                closing: false,
                            };
                            this.keep_beside(session, chat, Some(own), window, cx);
                            this.settle_chat_windows(cx);
                        }
                        (Err(error), _) => {
                            this.extras.notice =
                                format!("Couldn\u{2019}t open a window for the chat: {error}");
                        }
                        _ => {}
                    }
                    cx.notify();
                })
            });
        });
        cx.notify();
    }

    /// The chat in use moves to a window of its own.
    pub(in crate::ui) fn open_in_window_here(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.session_in_use().map(str::to_owned) {
            self.open_in_window(&session, window, cx);
        }
    }

    fn window_title(&self, session: &str) -> String {
        let mut roster = self.view.sessions.roster.iter();
        let session = roster.find(|s| s.id.as_str() == session);
        let title = session.map(|session| self.session_title(session));
        chat_title(title.as_deref())
    }

    /// The main window goes on with the next session of the list.
    fn go_to_another(&mut self, session: &str, window: &mut Window, cx: &mut Context<Self>) {
        match self.next_but(session, cx) {
            Some(next) => self.command(Command::Select(next.into()), cx),
            None => self.show_new_session(window, cx),
        }
    }

    /// The one of the list after `session` that has no window of its own.
    fn next_but(&self, session: &str, cx: &App) -> Option<String> {
        let listed: Vec<String> = self
            .visible_sessions(cx)
            .into_iter()
            .map(|ix| self.view.sessions.roster[ix].id.to_string())
            .collect();
        let others: Vec<String> = listed
            .iter()
            .filter(|id| *id != session && self.window_side(id).is_none())
            .cloned()
            .collect();
        wks_native::shell::navigation::next_after_removal(&listed, &others, session)
    }

    /// Bring the window of `session` forward. `false` when it has none.
    pub(in crate::ui) fn raise_chat_window(
        &mut self,
        session: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(own) = self
            .window_side(session)
            .and_then(|side| side.window.as_ref())
        else {
            return false;
        };
        let handle = own.handle;
        self.split.raised = Some(session.to_owned());
        self.note_raised(session);
        self.split.last_raised = self.split.raised.clone();
        let this = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = this.update(cx, |this, _| this.split.raised = None);
            let _ = handle.update(cx, |_, window, _| window.activate_window());
        });
        // Not every desktop lets an app raise a window.
        self.extras.notice = ELSEWHERE.into();
        cx.notify();
        true
    }

    /// Do `act` in the chat of `session` when that has a window of its own,
    /// which comes forward. `false` when it has none.
    pub(in crate::ui) fn send_to_window(
        &mut self,
        session: &str,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>),
    ) -> bool {
        self.in_chat_window(session, cx, act).is_some() && self.raise_chat_window(session, cx)
    }

    /// The session this window is on, when its chat is in a window of its
    /// own: there was no other to go on with. The chat here rests, and a note
    /// is drawn in its place.
    pub(in crate::ui) fn selected_in_window(&self) -> Option<&str> {
        if !self.owns_window() || self.open_split().is_some() {
            return None;
        }
        let selected = self.view.sessions.selected.as_ref()?.as_str();
        self.window_side(selected).map(|side| side.session.as_str())
    }

    /// `session` is wanted in the main window: its own closes. `false` when
    /// that has to ask about unsaved edits first.
    pub(in crate::ui) fn take_from_window(
        &mut self,
        session: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(side) = self.window_side(session) else {
            return true;
        };
        let chat = side.chat.clone();
        let why = if chat.read(cx).has_unsaved_edits(cx) {
            "That chat has unsaved edits in its own window. Save or discard them first."
        } else if chat.read(cx).half_written_comment(cx) {
            "That chat has a review comment in its own window that is not saved yet."
        } else if chat.read(cx).waits_for_hub() {
            "That chat is still sending in its own window. Try again in a moment."
        } else {
            self.end_chat_window(&chat, cx);
            return true;
        };
        self.raise_chat_window(session, cx);
        self.extras.notice = why.into();
        false
    }

    /// Nothing in it is unfinished.
    fn may_close_window(&self, cx: &App) -> bool {
        !self.has_unsaved_edits(cx) && !self.waits_for_hub() && !self.half_written_comment(cx)
    }

    /// Close the window of `session`, unless something in it is unfinished.
    pub(in crate::ui) fn end_if_done(&mut self, session: &str, cx: &mut Context<Self>) {
        let Some(chat) = self.chat_in_window(session).cloned() else {
            return;
        };
        if chat.read(cx).may_close_window(cx) {
            self.end_chat_window(&chat, cx);
        }
    }

    /// Close the window of `chat`. What is typed is the store's; it goes
    /// itself once nothing it sent is unanswered.
    fn end_chat_window(&mut self, chat: &Entity<Workspace>, cx: &mut Context<Self>) {
        let mut chats = self.split.chats.iter_mut();
        let Some(side) = chats.find(|side| side.chat == *chat) else {
            return;
        };
        let Some(own) = side.window.take() else {
            return;
        };
        chat.update(cx, |chat, cx| {
            chat.close_popout_window(cx);
            chat.close_terminal_popout(cx);
            chat.close_browser_popout(cx);
            chat.rest(cx);
        });
        self.split.chats.retain(|side| side.chat != *chat);
        cx.defer(move |cx| {
            let _ = own.handle.update(cx, |_, window, _| window.remove_window());
        });
        self.save_kept_drafts(cx);
        cx.notify();
    }

    /// Its close button was pressed. `false` keeps it open: it asks about
    /// unsaved edits, or waits for what it sent.
    fn chat_window_closing(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let id = window.window_handle().window_id();
        let mut chats = self.split.chats.iter_mut();
        let Some(side) = chats.find(|side| side.window.as_ref().is_some_and(|w| w.id() == id))
        else {
            return true;
        };
        let chat = side.chat.clone();
        if chat.update(cx, |chat, cx| !chat.confirm_chat_close(window, cx)) {
            return false;
        }
        if side.waits(cx) {
            return false;
        }
        self.end_chat_window(&chat, cx);
        true
    }

    /// The editor of `chat` had its question answered, which was about closing
    /// that chat's window: this goes on.
    pub(in crate::ui) fn chat_window_answered(
        &mut self,
        chat: gpui::EntityId,
        cx: &mut Context<Self>,
    ) {
        let mut chats = self.split.chats.iter_mut();
        let Some(side) = chats.find(|side| side.chat.entity_id() == chat) else {
            return;
        };
        if side.waits(cx) {
            return;
        }
        let chat = side.chat.clone();
        self.end_chat_window(&chat, cx);
    }

    /// A window that waited for an answer closes with it.
    pub(super) fn settle_chat_window(&mut self, chat: &Entity<Workspace>, cx: &mut Context<Self>) {
        let mut chats = self.split.chats.iter();
        let side = chats.find(|side| side.chat == *chat);
        let closing = side
            .and_then(|side| side.window.as_ref())
            .is_some_and(|w| w.closing);
        if closing && chat.read(cx).may_close_window(cx) {
            self.end_chat_window(&chat.clone(), cx);
        }
    }

    /// The main window can be on a session that has a window of its own: then
    /// its chat rests. A window whose session is archived goes.
    pub(super) fn settle_chat_windows(&mut self, cx: &mut Context<Self>) {
        if self.selected_in_window().is_some() {
            self.rest(cx);
        }
        for session in self.chats_in_windows() {
            if self.archived(&session) {
                self.end_if_done(&session, cx);
            }
        }
    }

    /// This chat goes back to the main window.
    fn bring_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.view.sessions.selected.clone() else {
            return;
        };
        self.ask_window(window, cx, move |this, window, cx| {
            if this.take_from_window(session.as_str(), cx) {
                this.pick_session(session, false, window, cx);
                this.composer
                    .update(cx, |input, cx| input.focus(window, cx));
            }
        });
    }

    /// The note for that is what the window shows.
    pub(in crate::ui) fn render_elsewhere(&self) -> bool {
        self.screen == Screen::Conversation
            && !self.new_session
            && self.selected_in_window().is_some()
    }

    /// In place of a chat that is in its own window.
    pub(in crate::ui) fn render_chat_elsewhere(&self, cx: &mut Context<Self>) -> Option<Div> {
        let session = self.selected_in_window()?;
        let going = self.navigation_selected.as_ref();
        if going.is_some_and(|to| to.as_str() != session) {
            // Another chat is about to be here.
            return Some(div().size_full().children(chrome::page_drag_strip()));
        }
        let p = self.palette();
        let (show, back) = (session.to_owned(), session.to_owned());
        let show = self
            .quiet_button("show-own-window", "Show it", IconName::ExternalLink, true)
            .debug_selector(|| "show-own-window".into())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.raise_chat_window(&show, cx);
            }));
        let back = self
            .quiet_button(
                "take-from-window",
                "Bring it back here",
                IconName::Minimize,
                true,
            )
            .debug_selector(|| "take-from-window".into())
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.take_from_window(&back, cx) {
                    this.wake(window, cx);
                    this.composer
                        .update(cx, |input, cx| input.focus(window, cx));
                }
            }));
        Some(
            div()
                .debug_selector(|| "chat-elsewhere".into())
                .size_full()
                .flex()
                .flex_col()
                .children(chrome::page_drag_strip())
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_3()
                        .child(
                            div()
                                .text_size(px(scale::BODY))
                                .text_color(rgb(p.muted))
                                .child("This chat is in a window of its own."),
                        )
                        .child(div().flex().gap_2().child(show).child(back)),
                ),
        )
    }

    /// The button at the end of a chat's title: it leaves the split, or goes
    /// back to the main window.
    pub(in crate::ui) fn render_leave(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        if !self.in_own_window() {
            return self.render_leave_split(cx).into_any_element();
        }
        self.icon_button(
            "leave-own-window",
            "Bring back to the main window",
            IconName::Minimize,
            true,
        )
        .debug_selector(|| "leave-own-window".into())
        .on_click(cx.listener(|this, _, window, cx| this.bring_back(window, cx)))
        .into_any_element()
    }

    /// Before a chat's own window is drawn: it is called what the chat is,
    /// which has all of it but its panel's part.
    pub(in crate::ui) fn settle_own_window(&mut self, window: &mut Window) {
        if !self.in_own_window() {
            return;
        }
        let mut room = gpui::Bounds::new(Default::default(), window.viewport_size());
        let docked = self.viewer_in_slot() || self.tasks_showing() || self.browser_showing();
        match self.dock(window).filter(|_| docked) {
            Some(Dock::Side(width)) => room.size.width -= px(width),
            Some(Dock::Below { height, .. }) => room.size.height -= px(height),
            None => {}
        }
        self.chat_room = Some(room);
        let title = self.selected_session().map(|s| self.session_title(s));
        let title = chat_title(title.as_deref());
        if self.own_window_title != title {
            window.set_window_title(&title);
            self.own_window_title = title;
        }
    }
}

impl SideChat {
    /// Its window was closed: whether it stays until something is finished,
    /// which it says. Closing it again closes it.
    fn waits(&mut self, cx: &mut App) -> bool {
        let Some(own) = &mut self.window else {
            return false;
        };
        if own.closing || self.chat.read(cx).may_close_window(cx) {
            return false;
        }
        own.closing = true;
        self.chat.update(cx, |chat, cx| {
            let why = if chat.waits_for_hub() {
                SENDING
            } else {
                COMMENT
            };
            chat.extras.notice = why.into();
            cx.notify();
        });
        true
    }
}

impl ChatWindow {
    fn id(&self) -> WindowId {
        self.handle.window_id()
    }
}

fn chat_title(title: Option<&str>) -> String {
    match title.filter(|title| !title.is_empty()) {
        Some(title) => format!("{title} \u{2014} Workspacer"),
        None => "Workspacer".to_owned(),
    }
}

/// The close button asks the main window's workspace first.
fn close_with_care(owner: gpui::WeakEntity<Workspace>, window: &mut Window, cx: &mut App) {
    window.on_window_should_close(cx, move |window, cx| {
        let closes = owner.update(cx, |this, cx| this.chat_window_closing(window, cx));
        closes.unwrap_or(true)
    });
}

fn open_window(
    title: &str,
    cx: &mut App,
    chat: impl FnOnce(&mut Window, &mut App) -> Entity<Workspace>,
) -> anyhow::Result<WindowHandle<Root>> {
    let bounds = gpui::Bounds::centered(None, gpui::size(px(760.), px(780.)), cx);
    cx.open_window(
        gpui::WindowOptions {
            window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
            window_min_size: Some(gpui::size(px(400.), px(320.))),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some(title.to_owned().into()),
                ..Default::default()
            }),
            app_id: Some("workspacer-native".into()),
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title(title);
            window.set_app_id("workspacer-native");
            let chat = chat(window, cx);
            cx.new(|cx| Root::new(chat, window, cx))
        },
    )
}
