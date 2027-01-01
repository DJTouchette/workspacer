//! Chats side by side: which workspace shows which chat of the split on
//! screen, and where.
//!
//! The window's own workspace shows one of the chats (the *home* chat) in
//! its place among them, inside its main view; every other has a workspace
//! of its own (see [`side_chat`]), drawn beside that view over the slot kept
//! for it. No chat moves between workspaces. A workspace whose chat leaves
//! the screen rests, and goes once nothing it started is unfinished.
//!
//! What is kept, and how the room is shared, is [`wks_native::shell::splits`].
use super::*;
use gpui::{Bounds, Pixels, Size};
use wks_native::shell::splits::{self, Beside, Fit, MIN_HEIGHT, MIN_WIDTH, Split, Splits};

/// Room the strip of names takes when only one chat fits.
const STRIP_HEIGHT: f32 = 36.;
/// How long separating chats can be undone.
const UNDO: std::time::Duration = std::time::Duration::from_secs(6);
/// How far to either side of a divider it can be taken hold of.
const DIVIDER_REACH: f32 = 4.;
/// The line that marks the chat in use.
const ACTIVE_LINE: f32 = 2.;
/// What the close button takes from the title row.
pub(in crate::ui) const CLOSE_ROOM: f32 = 40.;

const OPENING: &str = "That chat is still opening. Try again in a moment.";
const FULL: &str = "A split holds three chats. Close one to open another beside them.";

/// Ctrl+Alt+Left or Right.
pub(in crate::ui) fn steps_between_chats(key: &gpui::Keystroke) -> bool {
    let m = &key.modifiers;
    m.control && m.alt && !m.shift && !m.platform && matches!(key.key.as_str(), "left" | "right")
}

/// A chat in a workspace of its own.
pub(super) struct SideChat {
    pub(super) session: String,
    pub(super) chat: Entity<Workspace>,
    /// Off the screen, finishing what it started.
    pub(super) resting: bool,
    /// The subagent it had open when the sidebar last marked it.
    child: Option<wks_native::controller::ChildTarget>,
    /// Its file, browser or tasks, docked in the window.
    panel: Entity<side_panel::SidePanel>,
    /// The window it has to itself; it is no part of a split then.
    pub(super) window: Option<chat_window::ChatWindow>,
    _watch: gpui::Subscription,
}

/// A divider being dragged: the chat before it, where the pointer was and
/// the split as it was then.
struct Drag {
    ix: usize,
    from: Pixels,
    /// As it was drawn when the drag began, and is now.
    start: Split,
    split: Split,
    moved: bool,
}

#[derive(Default)]
pub(in crate::ui) struct SplitUi {
    /// This hub's splits.
    saved: Splits,
    /// Read from the file, and what is in it.
    written: Splits,
    path: Option<std::path::PathBuf>,
    /// The split that was open last time is on screen again (or none was).
    restored: bool,
    /// So is the chat that was open by itself, or another was opened first.
    reopened: bool,
    pub(super) chats: Vec<SideChat>,
    /// A session just gone to, in its own window: for the rest of this
    /// update it is the one in use.
    pub(super) raised: Option<String>,
    /// The last one, until the window goes to another session itself.
    pub(in crate::ui) last_raised: Option<String>,
    /// The chat the window's own workspace shows, while a split is open.
    /// `None`: all of them have workspaces of their own.
    home: Option<String>,
    /// The window's workspace has got to `home`: from then on, its going
    /// elsewhere leaves the split.
    arrived: bool,
    /// The window's connection was told to open it.
    told: bool,
    /// The room for all of them, as last laid out.
    room: Option<Size<Pixels>>,
    /// The window's own chat was given a part of it.
    shares_room: bool,
    /// Where each chat with a workspace of its own goes, by session.
    slots: HashMap<String, Bounds<Pixels>>,
    drag: Option<Drag>,
    /// The sidebar was made a rail for the split, to be put back; and what
    /// that was decided for, so the user's own choice stands after it.
    railed: bool,
    railed_for: Option<(Option<u64>, usize, u32)>,
    /// A resting chat with unsaved edits, shown while the app asks about them.
    asking: Option<String>,
    /// A chat with a page about its session open: it has the whole place,
    /// as a page of the window's own chat does.
    page: Option<String>,
    pub(super) panel: side_panel::PanelPlace,
    /// Archived out of a split, to go back when they are restored.
    taken: Vec<splits::Taken>,
    /// Separated a moment ago, to be put back by its Undo.
    separated: Option<(splits::Separated, gpui::Task<()>)>,
    /// Opened here though archived: they stay until they are closed.
    opened_archived: std::collections::HashSet<String>,
    /// Deleted for good, still to be taken out.
    deleted: Vec<String>,
    /// Counts the panels that were opened, to know the last.
    pub(super) panels: u64,
}

impl SplitUi {
    fn side(&self, session: &str) -> Option<&SideChat> {
        self.chats
            .iter()
            .find(|side| side.beside() && side.session == session)
    }
}

impl SideChat {
    /// On the main window's screen, or it would be but for a page or the
    /// room.
    fn beside(&self) -> bool {
        !self.resting && self.window.is_none()
    }
}

impl Workspace {
    /// Several chats can be on screen: switched on, and the window is not
    /// pinned to one session.
    pub(in crate::ui) fn splits_on(&self) -> bool {
        self.owns_window() && self.settings.side_by_side && self.requested_session.is_none()
    }

    /// Read this hub's splits, once its settings are known.
    pub(in crate::ui) fn load_splits(&mut self) {
        let path = self.settings_path.as_deref().filter(|_| !self.demo);
        let path = path.map(splits::path);
        let saved = path
            .as_deref()
            .map(|path| splits::load(path, &self.project_scope))
            .unwrap_or_default();
        self.split = SplitUi {
            written: saved.clone(),
            saved,
            path,
            ..Default::default()
        };
    }

    fn save_splits(&mut self) {
        if self.split.saved == self.split.written {
            return;
        }
        if let Some(path) = &self.split.path {
            let (saved, hub) = (&self.split.saved, &self.project_scope);
            let mut written = self.split.written.clone();
            written.alone = saved.alone.clone();
            let result = match written == *saved {
                true => splits::save_alone(path, hub, saved.alone.clone()),
                false => splits::save(path, hub, saved),
            };
            if let Err(error) = result {
                eprintln!("Could not save the chats side by side: {error}");
            }
        }
        self.split.written = self.split.saved.clone();
    }

    /// The split on screen or behind the open page. Not the one from last
    /// time until the hub has answered: the window says so meanwhile.
    pub(in crate::ui) fn open_split(&self) -> Option<&Split> {
        let on = self.splits_on() && self.split.restored;
        self.split.saved.shown().filter(|_| on)
    }

    /// The conversation is what the window shows, with a split open.
    pub(in crate::ui) fn split_showing(&self) -> bool {
        self.screen == Screen::Conversation && !self.new_session && self.open_split().is_some()
    }

    /// This chat shares the window with others: it can be closed by itself.
    pub(in crate::ui) fn in_split(&self) -> bool {
        !self.owns_window() || self.split_showing()
    }

    /// The conversation of `session` is one of the open split's.
    pub(in crate::ui) fn in_open_split(&self, session: &str) -> bool {
        self.open_split()
            .is_some_and(|split| split.place(session).is_some())
    }

    /// The session the window is on: the one in use of several.
    pub(in crate::ui) fn session_in_use(&self) -> Option<&str> {
        let open = self
            .navigation_selected
            .as_ref()
            .or(self.view.sessions.selected.as_ref());
        match self.open_split() {
            Some(split) => split.active(),
            None => open.map(|id| id.as_str()),
        }
    }

    /// The session on screen: the one in use of several.
    pub(in crate::ui) fn session_on_screen(&self) -> Option<&str> {
        match self.open_split() {
            Some(split) => split.active(),
            None => self.view.sessions.selected.as_ref().map(|id| id.as_str()),
        }
    }

    /// A chat beside the window's own is the one in use.
    pub(in crate::ui) fn side_in_use(&self) -> bool {
        let active = self.open_split().and_then(Split::active);
        active.is_some_and(|id| self.split.home.as_deref() != Some(id))
    }

    /// The chat in use, when that is not the window's own.
    pub(in crate::ui) fn chat_in_use(&self) -> Option<&Entity<Workspace>> {
        let active = self.open_split().and_then(Split::active)?;
        self.side_showing(active)
    }

    /// `session` can be opened next to what is on screen.
    pub(in crate::ui) fn may_open_beside(&self, session: &str) -> bool {
        self.splits_on()
            && !self.in_open_split(session)
            && self.session_in_use().is_some_and(|open| open != session)
    }

    /// Do `act` in the chat in use, which may be one beside the window's own
    /// and is then shown, whatever page covers it.
    pub(in crate::ui) fn with_chat_in_use(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>),
    ) {
        if let Some(raised) = self.split.raised.clone() {
            self.in_chat_window(&raised, cx, act);
            return;
        }
        // Not when the window is on its way to another session.
        let going = self.navigation_selected.as_ref().map(|id| id.as_str());
        let (opening, wait) = &self.open_wait;
        let opening = opening.as_ref().filter(|_| wait.pending());
        let stays = |on: &str| {
            going.is_none_or(|to| to == on) && opening.is_none_or(|to| to.as_str() == on)
        };
        let elsewhere = self.selected_in_window();
        let elsewhere = elsewhere.filter(|on| !self.new_session && stays(on));
        if let Some(session) = elsewhere.map(str::to_owned) {
            self.send_to_window(&session, cx, act);
            return;
        }
        if !self.side_in_use() {
            act(self, window, cx);
            return;
        }
        match self.chat_in_use().cloned() {
            Some(chat) => {
                if !self.split_showing() {
                    self.show_screen(Screen::Conversation, window, cx);
                }
                // Not under the form of a session being started.
                if self.split_showing() {
                    chat.update(cx, |chat, cx| act(chat, window, cx));
                }
            }
            // It has no connection yet. Another chat is not the one meant.
            None => {
                self.extras.notice = OPENING.into();
                cx.notify();
            }
        }
    }

    /// A session is being started: its form stays until that is done.
    pub(in crate::ui) fn launching(&self) -> bool {
        self.spawn_pending || self.view.launch.creating
    }

    /// Show `session`: where it is, when its chat is on screen, else by
    /// itself, under whatever page is open.
    pub(in crate::ui) fn go_to_session(
        &mut self,
        session: wks_native::kernel::SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let asked = session.clone();
        if self.ask_window(window, cx, move |this, window, cx| {
            this.go_to_session(asked, window, cx)
        }) {
            return;
        }
        if self.raise_chat_window(session.as_str(), cx) {
            return;
        }
        self.split.last_raised = None;
        if !self.in_open_split(session.as_str()) {
            self.command(Command::Select(session), cx);
            return;
        }
        let covered = self.launching() && self.new_session;
        if !covered {
            self.new_session = false;
            self.screen = Screen::Conversation;
        }
        self.close_peek(window, cx);
        self.use_chat(session.as_str(), cx);
        if covered {
            return;
        }
        self.with_chat_in_use(window, cx, |chat, _, cx| {
            chat.screen = Screen::Conversation;
            if chat.view.sessions.child.is_some() {
                chat.command(Command::ViewChild(None), cx);
            }
            cx.notify();
        });
        self.focus_active(window, cx);
        cx.notify();
    }

    /// A session picked in a list: with Ctrl (Cmd on a Mac) or the middle
    /// button it opens beside the chat in use.
    pub(in crate::ui) fn pick_session(
        &mut self,
        session: wks_native::kernel::SessionId,
        beside: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if beside && self.splits_on() {
            self.open_beside(session.as_str(), window, cx);
        } else if !self.raise_chat_window(session.as_str(), cx) {
            self.new_session = false;
            self.screen = Screen::Conversation;
            self.go_to_session(session, window, cx);
        }
    }

    /// The keyboard goes to the chat `step` places on.
    pub(in crate::ui) fn step_chat(
        &mut self,
        step: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.split_showing() {
            cx.propagate();
            return;
        }
        let split = self.open_split();
        let to = split.and_then(|split| {
            let ix = split.active.checked_add_signed(step)?;
            split.chats.get(ix).cloned()
        });
        if let Some(to) = to {
            let normal = self.in_normal_mode(window, cx);
            self.use_chat(&to, cx);
            self.focus_active_in(normal, window, cx);
        }
    }

    /// Take the chat in use off the screen.
    pub(in crate::ui) fn close_chat_in_use(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let showing = self.split_showing();
        let active = self.open_split().filter(|_| showing);
        match active.and_then(Split::active).map(str::to_owned) {
            Some(session) => {
                let normal = self.in_normal_mode(window, cx);
                self.close_in_split(&session, window, cx);
                self.focus_active_in(normal, window, cx);
            }
            None => cx.propagate(),
        }
    }

    /// Choose a chat to open beside the one in use.
    pub(in crate::ui) fn choose_beside(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.splits_on() {
            cx.propagate();
            return;
        }
        let full = self
            .open_split()
            .is_some_and(|split| split.chats.len() >= splits::MOST);
        if full {
            self.extras.notice = FULL.into();
            cx.notify();
        } else if self.session_in_use().is_some() {
            self.toggle_omni_beside(window, cx);
        }
    }

    /// The same from the switcher, which has the keyboard to give back.
    pub(in crate::ui) fn choose_beside_here(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choose_beside(window, cx);
        // Full: the switcher did not open.
        if self.split_showing() && !self.omni.open {
            self.focus_active(window, cx);
        }
    }

    /// The keyboard goes back to the chat it came from.
    fn say_full(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.extras.notice = FULL.into();
        if self.split_showing() {
            self.focus_active(window, cx);
        } else {
            window.focus(&self.focus);
        }
        cx.notify();
    }

    /// Open `session` beside the chat in use.
    pub(in crate::ui) fn open_beside(
        &mut self,
        session: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.splits_on() {
            return;
        }
        let shown = self.navigation_selected.clone();
        let Some(shown) = shown.or_else(|| self.view.sessions.selected.clone()) else {
            self.pick_session(session.into(), false, window, cx);
            return;
        };
        if self.open_split().is_none() && self.chat_in_window(shown.as_str()).is_some() {
            // There is no chat here to be beside.
            self.pick_session(session.into(), false, window, cx);
            return;
        }
        self.close_peek(window, cx);
        if !self.take_from_window(session, cx) {
            return;
        }
        for id in [shown.as_str(), session] {
            if self.archived(id) {
                self.split.opened_archived.insert(id.to_owned());
            }
        }
        match self.split.saved.beside(shown.as_str(), session) {
            Beside::Shown => self.show_split(window, cx),
            Beside::Full => self.say_full(window, cx),
            Beside::Same => {
                self.pick_session(session.into(), false, window, cx);
                self.focus_active(window, cx);
            }
        }
    }

    /// Open one of the kept splits, on `session` or the chat last in use.
    pub(in crate::ui) fn open_split_on(
        &mut self,
        id: u64,
        session: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.splits_on() || self.split.saved.get(id).is_none() {
            return;
        }
        // The chats are under it.
        self.close_peek(window, cx);
        let chats = self.split.saved.get(id).map(|split| split.chats.clone());
        for chat in chats.unwrap_or_default() {
            if !self.take_from_window(&chat, cx) {
                return;
            }
        }
        let Some(split) = self.split.saved.get_mut(id) else {
            return;
        };
        if let Some(ix) = session.and_then(|session| split.place(session)) {
            split.active = ix;
        }
        self.split.saved.open = Some(id);
        self.show_split(window, cx);
    }

    /// The side chat that shows `session`, while it is on screen.
    pub(in crate::ui) fn side_showing(&self, session: &str) -> Option<&Entity<Workspace>> {
        self.split.side(session).map(|side| &side.chat)
    }

    /// The chats beside the window's own that are on screen, or would be but
    /// for a page or the room.
    pub(in crate::ui) fn chats_on_screen(&self) -> Vec<Entity<Workspace>> {
        let chats = self.split.chats.iter().filter(|side| side.beside());
        chats.map(|side| side.chat.clone()).collect()
    }

    /// The panel of `chat`, which has the place for it.
    pub(in crate::ui) fn render_side_panel(
        &self,
        chat: &Entity<Workspace>,
        window: &Window,
        cx: &App,
    ) -> Option<gpui::AnyElement> {
        chat.read(cx).dock(window)?;
        let side = self.split.chats.iter().find(|side| side.chat == *chat)?;
        Some(side.panel.clone().into_any_element())
    }

    /// One chat covers the others: its page, or its editor's question.
    fn covering(&self) -> Option<&String> {
        self.split.asking.as_ref().or(self.split.page.as_ref())
    }

    /// Find the chat that has a page open, the one in use first.
    fn settle_page(&mut self, cx: &mut Context<Self>) {
        let active = self.open_split().and_then(Split::active);
        let on_page =
            |side: &&SideChat| side.beside() && side.chat.read(cx).screen != Screen::Conversation;
        let mut pages: Vec<_> = self.split.chats.iter().filter(on_page).collect();
        pages.sort_by_key(|side| Some(side.session.as_str()) != active);
        let page = pages.first().map(|side| side.session.clone());
        if self.split.page != page {
            self.split.page = page;
            cx.notify();
        }
    }

    /// `None`: it goes by its chats' names.
    pub(in crate::ui) fn rename_split(
        &mut self,
        id: u64,
        name: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(split) = self.split.saved.get_mut(id) {
            split.name = name;
            self.save_splits();
        }
        cx.notify();
    }

    /// Undo a split. Of one that is open, the chat in use stays on screen.
    pub(in crate::ui) fn separate_split(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self.split.saved.shown().filter(|split| split.id == id);
        let stays = open.and_then(Split::active).map(str::to_owned);
        let showing = self.split_showing();
        if let Some(separated) = self.split.saved.separate(id) {
            let lapse = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(UNDO).await;
                let _ = this.update(cx, |this, cx| {
                    this.split.separated = None;
                    cx.notify();
                });
            });
            self.split.separated = Some((separated, lapse));
        }
        self.split.taken.retain(|taken| taken.was.id != id);
        let Some(stays) = stays else {
            self.save_splits();
            cx.notify();
            return;
        };
        self.arrange_split(window, cx);
        self.show_alone(&stays, cx);
        // Behind another page there is no composer to go to.
        if showing {
            self.focus_active(window, cx);
        }
    }

    /// The split whose chats can still be put back side by side.
    pub(in crate::ui) fn separated(&self) -> Option<&Split> {
        let (separated, _) = self.split.separated.as_ref()?;
        let split = self.splits_on().then_some(&separated.split)?;
        let here = split.chats.iter().filter(|id| !self.kept_away(id));
        (here.count() > 1).then_some(split)
    }

    pub(in crate::ui) fn undo_separate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((separated, _)) = self.split.separated.take() else {
            return;
        };
        let selected = self.view.sessions.selected.as_ref();
        let shown = self.navigation_selected.as_ref().or(selected);
        let shown = shown.map(|id| id.to_string());
        let mut saved = std::mem::take(&mut self.split.saved);
        let opened = saved.rejoin(separated, shown.as_deref(), |id| self.kept_away(id));
        self.split.saved = saved;
        // One of them may be in a window of its own by now.
        let chats = self.open_split().map(|split| split.chats.clone());
        let chats = chats.filter(|_| opened).unwrap_or_default();
        if !chats.iter().all(|chat| self.take_from_window(chat, cx)) {
            self.split.saved.open = None;
        }
        self.arrange_split(window, cx);
        if self.split_showing() {
            self.focus_active(window, cx);
        }
    }

    /// The chat that is left of a split takes the whole place.
    fn show_alone(&mut self, session: &str, cx: &mut Context<Self>) {
        if !selected_is(&self.view, session) {
            self.command(Command::Select(session.into()), cx);
        }
    }

    fn show_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_session = false;
        self.screen = Screen::Conversation;
        self.split.restored = true;
        self.arrange_split(window, cx);
        self.focus_active(window, cx);
    }

    /// Take this chat off the screen; it goes on by itself.
    pub(in crate::ui) fn leave_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let me = cx.entity_id();
        if !self.ask_window(window, cx, move |this, window, cx| {
            let mut chats = this.split.chats.iter();
            let side = chats.find(|side| side.chat.entity_id() == me && !side.resting);
            if let Some(session) = side.map(|side| side.session.clone()) {
                this.close_in_split(&session, window, cx);
            }
        }) && let Some(home) = self.split.home.clone()
        {
            self.close_in_split(&home, window, cx);
        }
    }

    pub(in crate::ui) fn close_in_split(
        &mut self,
        session: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.open_split().map(|split| split.id) else {
            return;
        };
        let left = self.split.saved.take_out(id, session);
        self.split.taken.retain(|taken| taken.was.id != id);
        self.arrange_split(window, cx);
        if let Some(left) = left {
            self.show_alone(&left, cx);
        }
        self.focus_active(window, cx);
    }

    /// `session` was deleted for good.
    pub(in crate::ui) fn forget_in_splits(&mut self, session: &str) {
        self.split.taken.retain(|taken| taken.session != session);
        for taken in &mut self.split.taken {
            taken.was.forget(session);
        }
        if let Some((separated, _)) = &mut self.split.separated {
            separated.split.forget(session);
        }
        let mut chats = self.split.saved.all.iter().flat_map(|split| &split.chats);
        if !chats.any(|chat| chat == session) {
            return;
        }
        if self.splits_on() {
            self.split.deleted.push(session.to_owned());
        } else if self.owns_window() && self.requested_session.is_none() {
            // Switched off, the splits are kept without it.
            self.split.saved.take_away(session, &[]);
            self.save_splits();
        }
    }

    /// Archived, and not opened here all the same.
    fn kept_away(&self, id: &str) -> bool {
        self.archived(id) && !self.split.opened_archived.contains(id)
    }

    /// Nothing keeps a chat that was taken out of its split from it. The hub
    /// takes a deleted session off the archive too, and lists it no more.
    fn may_return(&self, taken: &splits::Taken) -> bool {
        let mut listed = self.view.sessions.roster.iter();
        !self.archived(&taken.session) && listed.any(|s| s.id.as_str() == taken.session) && {
            &self.split.saved
        }
        .can_return(taken, |id| self.kept_away(id))
    }

    /// An archived session leaves its splits, here or on another device, and
    /// is back in them when that is undone; one that is deleted is not.
    /// `here`: by a click in this window.
    pub(in crate::ui) fn settle_archived(
        &mut self,
        here: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.splits_on() || !self.split.restored {
            return;
        }
        let deleted = std::mem::take(&mut self.split.deleted);
        let mut opened = std::mem::take(&mut self.split.opened_archived);
        opened.retain(|id| self.archived(id));
        self.split.opened_archived = opened;
        let chats = self.split.saved.all.iter().flat_map(|split| &split.chats);
        let archived = chats.filter(|id| self.kept_away(id));
        let gone: std::collections::BTreeSet<String> = archived.chain(&deleted).cloned().collect();
        let waiting = std::mem::take(&mut self.split.taken);
        if gone.is_empty() && !waiting.iter().any(|taken| self.may_return(taken)) {
            self.split.taken = waiting;
            return;
        }
        let was = self
            .open_split()
            .map(|split| (split.id, split.chats.clone()));
        let in_use = self.open_split().and_then(Split::active).map(str::to_owned);
        // Another device's doing takes the keyboard from nothing else.
        let typing = here
            || self.focus.is_focused(window)
            || window.focused(cx).is_none()
            || match self.chat_in_use() {
                Some(chat) => chat.read(cx).keyboard_inside(window, cx),
                None => self.composer.read(cx).focus_handle(cx).is_focused(window),
            };
        let normal = self.in_normal_mode(window, cx);
        let mut went = Vec::new();
        for session in &gone {
            let before = [&waiting[..], &went[..]].concat();
            let taken = self.split.saved.take_away(session, &before);
            if !deleted.contains(session) {
                went.extend(taken);
            }
        }
        let (back, mut waiting): (Vec<_>, Vec<_>) =
            { waiting.into_iter() }.partition(|taken| self.may_return(taken));
        waiting.extend(went);
        self.split.taken = waiting;
        let shown = self
            .navigation_selected
            .as_ref()
            .or(self.view.sessions.selected.as_ref());
        let shown = shown.map(|id| id.to_string());
        // The last one that went is the first to come back.
        for taken in back.into_iter().rev() {
            let mut saved = std::mem::take(&mut self.split.saved);
            saved.put_back(taken, shown.as_deref(), |id| {
                // One that waits for its own return may have been deleted.
                self.kept_away(id) || self.split.taken.iter().any(|taken| taken.session == id)
            });
            self.split.saved = saved;
        }
        let now = self
            .open_split()
            .map(|split| (split.id, split.chats.clone()));
        if was == now {
            self.save_splits();
            cx.notify();
            return;
        }
        let ended = was.is_some() && now.is_none();
        self.arrange_split(window, cx);
        if let Some((_, chats)) = was.filter(|_| now.is_none()) {
            // What is left of the split that was on screen.
            let left = chats.iter().find(|id| !gone.contains(*id));
            if let Some(left) = left.cloned() {
                self.show_alone(&left, cx);
            }
        }
        // The keyboard was in the chat that went, or in one that is the
        // window's own from now on.
        let showing = self.screen == Screen::Conversation && !self.new_session;
        let moved = typing && (ended || in_use.is_some_and(|id| gone.contains(&id)));
        if showing && (here || moved) {
            self.focus_active_in(normal, window, cx);
        }
    }

    /// The window's workspace is told to open a chat: it opens by itself, and
    /// the split stays in the list.
    pub(in crate::ui) fn leave_split_for_one(&mut self, cx: &mut Context<Self>) {
        // Another window's splits are not this one's to change.
        if self.splits_on() && self.split.saved.open.take().is_some() {
            self.split.home = None;
            self.split.drag = None;
            self.rest_all(&[], cx);
            self.save_splits();
        }
    }

    /// Rest every chat but those of `keep`.
    fn rest_all(&mut self, keep: &[String], cx: &mut Context<Self>) {
        for side in &mut self.split.chats {
            if side.beside() && !keep.contains(&side.session) {
                side.resting = true;
                side.chat.update(cx, |chat, cx| chat.rest(cx));
            }
        }
        self.drop_rested(cx);
        // One that is gone says nothing of its page any more.
        self.settle_page(cx);
    }

    /// Let go of the resting chats that are done.
    pub(super) fn drop_rested(&mut self, cx: &mut Context<Self>) {
        let done = |side: &SideChat| side.resting && side.chat.read(cx).at_rest(cx);
        let (gone, kept) = std::mem::take(&mut self.split.chats)
            .into_iter()
            .partition(done);
        self.split.chats = kept;
        // Their last words are written as they go.
        drop::<Vec<SideChat>>(gone);
    }

    /// Give every chat of the open split its workspace, and rest the others.
    fn arrange_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.split.drag = None;
        let Some(split) = self.open_split().cloned() else {
            self.split.home = None;
            self.rest_all(&[], cx);
            self.wake(window, cx);
            self.save_splits();
            cx.notify();
            return;
        };
        let listed = |id: &str| {
            self.view
                .sessions
                .roster
                .iter()
                .any(|s| s.id.as_str() == id)
        };
        let selected = self.view.sessions.selected.as_ref().map(|id| id.as_str());
        let free = |id: &&String| self.split.side(id).is_none();
        let home = self
            .split
            .home
            .clone()
            .filter(|home| split.chats.contains(home))
            .or_else(|| {
                let mut chats = split.chats.iter().filter(free);
                chats.find(|id| Some(id.as_str()) == selected).cloned()
            })
            .or_else(|| {
                let active = split.chats.get(split.active);
                let chats = active.into_iter().chain(&split.chats);
                chats.filter(free).find(|id| listed(id)).cloned()
            });
        let others: Vec<String> = split
            .chats
            .iter()
            .filter(|id| Some(*id) != home.as_ref())
            .cloned()
            .collect();
        // First those that go: a session is in one chat at a time.
        self.rest_all(&others, cx);
        match &home {
            Some(id) => {
                // Nor is it there while the window is on its way elsewhere.
                let going = self.navigation_selected.as_ref();
                self.split.arrived =
                    selected_is(&self.view, id) && going.is_none_or(|to| to.as_str() == id);
                let told = self.split.told && self.split.home.as_ref() == Some(id);
                // Straight to the hub: `command` would leave the split.
                self.split.told =
                    self.split.arrived || told || self.select_session(id.as_str().into(), cx);
            }
            None => self.rest(cx),
        }
        let stays = home.is_some();
        self.split.home = home;
        if stays {
            self.wake(window, cx);
        }
        for session in others {
            self.show_beside(session, window, cx);
        }
        self.save_splits();
        cx.notify();
    }

    fn show_beside(&mut self, session: String, window: &mut Window, cx: &mut Context<Self>) {
        // One on screen first: a resting chat can have come to the same
        // session by itself.
        if self.split.side(&session).is_some() {
            return;
        }
        let mut resting = self.split.chats.iter_mut().filter(|s| s.window.is_none());
        if let Some(side) = resting.find(|s| s.session == session) {
            side.resting = false;
            side.chat.update(cx, |chat, cx| chat.wake(window, cx));
            return;
        }
        let controller = match self.controller.beside(session.as_str().into()) {
            Ok(controller) => controller,
            // Too busy just now, or gone: tried again with the next view.
            Err(error) => {
                self.local_notice = error.to_string();
                return;
            }
        };
        let (owner, shared, demo) = (cx.entity(), self.shared(), self.demo);
        let chat = cx.new(|cx| {
            let mut chat = Self::new_side_chat(&owner, shared, controller, demo, window, cx);
            // What its connection opens on, before it has said anything.
            Arc::make_mut(&mut chat.view).sessions.selected = Some(session.as_str().into());
            chat.take_draft(window, cx);
            chat
        });
        self.adopt_side_chat(&chat, cx);
        self.keep_beside(session, chat, None, window, cx);
    }

    pub(super) fn keep_beside(
        &mut self,
        session: String,
        chat: Entity<Workspace>,
        own_window: Option<chat_window::ChatWindow>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Something it was waiting for may have finished.
        let watch = cx.observe_in(&chat, window, |this, chat, window, cx| {
            this.follow_beside(chat.entity_id(), window, cx);
            this.follow_child(&chat, cx);
            this.settle_page(cx);
            this.settle_panel(window, cx);
            this.run_pending_command(window, cx);
            this.settle_chat_window(&chat, cx);
            if this.split.chats.iter().any(|side| side.resting) {
                this.drop_rested(cx);
            }
        });
        let panel = cx.new(|cx| side_panel::SidePanel::new(&chat, cx));
        self.split.chats.push(SideChat {
            panel,
            session,
            chat,
            window: own_window,
            resting: false,
            child: None,
            _watch: watch,
        });
    }

    /// After every view of the window's own connection: open again what was
    /// open last time, follow the window's chat out of the split, and try
    /// again for a chat that got no connection.
    pub(in crate::ui) fn sync_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.owns_window() {
            return;
        }
        self.settle_chat_windows(cx);
        if !self.splits_on() {
            let open = self.split.saved.shown().filter(|_| self.split.restored);
            let stays = open.and_then(Split::active).map(str::to_owned);
            if self.split.chats.iter().any(SideChat::beside) {
                self.arrange_split(window, cx);
            }
            if !self.settings.side_by_side {
                // Switched on again, the window stays where it is by then.
                self.split.saved.open = None;
                if let Some(stays) = stays {
                    self.show_alone(&stays, cx);
                }
            }
            return;
        }
        if !self.split.restored {
            if !self.sessions_listed() {
                return;
            }
            self.split.restored = true;
            if self.open_split().is_some() {
                self.arrange_split(window, cx);
                self.focus_active(window, cx);
            }
        }
        self.settle_archived(false, window, cx);
        if self.open_split().is_none() {
            self.wake(window, cx);
            return;
        }
        if let Some(home) = self.split.home.clone() {
            if selected_is(&self.view, &home) {
                self.split.arrived = true;
            } else if self.split.arrived {
                // A launch, or a session that is gone: the window follows it.
                self.leave_split_for_one(cx);
                self.wake(window, cx);
                cx.notify();
                return;
            }
        }
        let missing = self.open_split().is_some_and(|split| {
            let mut chats = split.chats.iter();
            chats.any(|id| Some(id) != self.split.home.as_ref() && self.split.side(id).is_none())
        });
        // Its connection was too busy to be told.
        let missing = missing || (self.split.home.is_some() && !self.split.told);
        if missing && self.view.shell.connected {
            self.arrange_split(window, cx);
        }
    }

    /// The hub has said which sessions there are.
    fn sessions_listed(&self) -> bool {
        let sessions = &self.view.sessions;
        self.view.shell.connected
            && (sessions.selected.is_some() || !(sessions.loading || sessions.roster.is_empty()))
    }

    /// After every view of the window's own connection: open again the chat
    /// that was open by itself last time, and from then on keep which one
    /// that is. Nothing else opens by itself: a chat on screen counts as read.
    /// One on a linked machine is waited for until it can be reached, or
    /// something else is opened.
    pub(in crate::ui) fn sync_last_chat(&mut self, cx: &mut Context<Self>) {
        if !self.owns_window() || self.requested_session.is_some() || !self.sessions_listed() {
            return;
        }
        if let Some(id) = &self.view.sessions.selected {
            self.split.reopened = true;
            if self.open_split().is_none() && self.split.saved.alone.as_deref() != Some(id.as_str())
            {
                self.split.saved.alone = Some(id.to_string());
                self.save_splits();
            }
            return;
        }
        if self.split.reopened || self.archive_loading() {
            return;
        }
        let opened = self.navigation_selected.is_some() || self.open_split().is_some();
        let last = self.split.saved.alone.clone().filter(|_| !opened);
        let roster = &self.view.sessions.roster;
        let listed = |id: &String| roster.iter().any(|s| s.id == *id && !self.unreachable(s));
        match last {
            Some(id) if !listed(&id) => {}
            Some(id) if !self.archived(&id) => {
                self.split.reopened = true;
                self.command(Command::Select(id.into()), cx);
            }
            _ => self.split.reopened = true,
        }
    }

    /// `session`'s chat is in use now: it has the line, and what is opened
    /// next opens beside it.
    fn use_chat(&mut self, session: &str, cx: &mut Context<Self>) {
        // Another chat's page makes way for the chats.
        if let Some(page) = self.split.page.take_if(|page| page != session)
            && let Some(chat) = self.side_showing(&page).cloned()
        {
            chat.update(cx, |chat, cx| {
                chat.screen = Screen::Conversation;
                cx.notify();
            });
            cx.notify();
        }
        let Some(split) = self.split.saved.shown_mut() else {
            return;
        };
        if let Some(ix) = split.place(session)
            && ix != split.active
        {
            split.active = ix;
            self.save_splits();
            cx.notify();
        }
    }

    /// The keyboard went into a chat's panel: that chat is in use.
    fn follow_panel_focus(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.split_showing() || self.split.page.is_some() {
            return;
        }
        let side = self
            .side_panel_focused(window, cx)
            .map(|chat| chat.entity_id());
        let mut sides = self.split.chats.iter();
        let session = match side {
            Some(id) => sides
                .find(|side| !side.resting && side.chat.entity_id() == id)
                .map(|side| side.session.clone()),
            None if self.viewer_has_focus(window, cx) || self.browser_has_focus(window, cx) => {
                self.split.home.clone()
            }
            None => None,
        };
        if let Some(session) = session {
            self.use_chat(&session, cx);
        }
    }

    /// The composer of this chat took the keyboard.
    pub(in crate::ui) fn composer_in_use(&mut self, cx: &mut Context<Self>) {
        if let side_chat::Role::SideChat { owner, .. } = &self.role {
            let (owner, session) = (owner.clone(), self.view.sessions.selected.clone());
            if let Some(session) = session.filter(|_| !self.resting) {
                cx.defer(move |cx| {
                    let _ = owner.update(cx, |owner, cx| owner.use_chat(session.as_str(), cx));
                });
            }
        } else if let Some(home) = self.split.home.clone() {
            self.use_chat(&home, cx);
        }
    }

    /// Single keys are commands where the keyboard is.
    fn in_normal_mode(&self, window: &Window, cx: &App) -> bool {
        let sides = self.split.chats.iter();
        self.settings.vim_navigation
            && (self.focus.is_focused(window) || { sides }
                .any(|side| side.chat.read(cx).focus.is_focused(window)))
    }

    /// To the chat in use, in Normal mode still when it was `normal`.
    fn focus_active_in(&mut self, normal: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_active(window, cx);
        if normal {
            let active = self.open_split().and_then(Split::active);
            let side = active.and_then(|id| self.split.side(id));
            window.focus(&side.map_or(self.focus.clone(), |s| s.chat.read(cx).focus.clone()));
        }
    }

    fn focus_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.open_split().and_then(Split::active);
        let side = active.and_then(|id| self.split.side(id));
        match side.map(|side| side.chat.clone()) {
            Some(chat) => chat.update(cx, |chat, cx| chat.take_keyboard(window, cx)),
            // Still opening: what is typed is not for another chat.
            None if self.side_in_use() => window.focus(&self.focus),
            None => self.take_keyboard(window, cx),
        }
    }

    /// To the open file when that covers the composer.
    fn take_keyboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.showing_pane().filter(|_| self.viewer_modal(window)) {
            Some(pane) => pane.read(cx).focus_content(window, cx),
            None => self
                .composer
                .update(cx, |input, cx| input.focus(window, cx)),
        }
    }

    /// The mouse went down in `session`'s chat: what is typed next goes
    /// there too, unless what was clicked takes the keyboard itself.
    fn click_chat(&mut self, session: &str, window: &mut Window, cx: &mut Context<Self>) {
        let split = self.open_split();
        let there = split.is_some_and(|split| split.place(session).is_some());
        if there && split.and_then(Split::active) != Some(session) {
            self.use_chat(session, cx);
            self.focus_active(window, cx);
        }
    }

    /// The mouse went down on this chat's composer, which keeps it from the
    /// chat behind.
    pub(in crate::ui) fn composer_clicked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_own_window() {
            return;
        }
        let me = cx.entity_id();
        if !self.ask_window(window, cx, move |this, window, cx| {
            let mut chats = this.split.chats.iter();
            let side = chats.find(|side| side.chat.entity_id() == me);
            if let Some(session) = side.map(|side| side.session.clone()) {
                this.click_chat(&session, window, cx);
            }
        }) && let Some(home) = self.split.home.clone()
        {
            self.click_chat(&home, window, cx);
        }
    }

    /// A chat's own connection opened another session: a branch, or one that
    /// goes on from this. It keeps its place, unless that one is on screen.
    fn follow_beside(&mut self, chat: gpui::EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self
            .split
            .chats
            .iter()
            .position(|side| side.chat.entity_id() == chat)
        else {
            return;
        };
        let side = &self.split.chats[at];
        let now = side.chat.read(cx).view.sessions.selected.clone();
        let Some(now) = now.filter(|now| now.as_str() != side.session) else {
            return;
        };
        let (was, resting) = (side.session.clone(), !side.beside());
        self.split.chats[at].session = now.to_string();
        if resting {
            return;
        }
        let Some(split) = self.split.saved.shown_mut() else {
            return;
        };
        if split.replace(&was, now.as_str()) {
            if let Some(bounds) = self.split.slots.remove(&was) {
                self.split.slots.insert(now.to_string(), bounds);
            }
            self.save_splits();
            cx.notify();
        } else {
            let side = &mut self.split.chats[at];
            side.resting = true;
            side.chat.update(cx, |chat, cx| chat.rest(cx));
            self.close_in_split(&was, window, cx);
        }
    }

    /// The sidebar marks the subagent a chat has open. It is drawn again
    /// for that alone, not for all that happens in the chat.
    fn follow_child(&mut self, chat: &Entity<Workspace>, cx: &mut Context<Self>) {
        let mut chats = self.split.chats.iter_mut();
        let Some(side) = chats.find(|side| side.chat == *chat) else {
            return;
        };
        let now = &chat.read(cx).view.sessions.child;
        if side.child != *now {
            side.child = now.clone();
            cx.notify();
        }
    }

    /// This chat goes off the screen. What is typed in it is the store's, for
    /// whoever shows its session next; what it started, it finishes.
    pub(super) fn rest(&mut self, cx: &mut Context<Self>) {
        if self.resting {
            return;
        }
        self.leave_unsent(cx);
        self.resting = true;
        self.on_screen = false;
        // Its page covers no split when it comes back.
        if !self.owns_window() {
            self.screen = Screen::Conversation;
        }
        self.rest_browser();
        cx.notify();
    }

    /// Back on the screen, with what was typed for its session meanwhile.
    pub(in crate::ui) fn wake(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.resting || self.selected_in_window().is_some() {
            return;
        }
        self.resting = false;
        let selected = self.view.sessions.selected.clone();
        let text = selected.and_then(|id| self.unsent().drafts.get(id.as_str()).cloned());
        let text = text.unwrap_or_default();
        if self.composer.read(cx).value().as_ref() != text {
            self.composer
                .update(cx, |input, cx| input.set_value(text, window, cx));
        }
        // Its question card is read back too, and its review comments.
        self.sync_review_comments();
        self.forget_question_card();
        let view = self.view.clone();
        self.sync_questions(&view, window, cx);
        cx.notify();
    }

    /// Nothing this chat started is unfinished: it can go.
    fn at_rest(&self, cx: &App) -> bool {
        let windows = self.viewer_popped_out()
            || self.terminal_in_window()
            || self.browser_in_window()
            || self.has_unsaved_edits(cx)
            || self.half_written_comment(cx);
        !(windows || self.waits_for_hub())
    }

    /// Something was sent and is not answered.
    pub(super) fn waits_for_hub(&self) -> bool {
        let (view, extras) = (&self.view, &self.extras);
        let waits = !view.sessions.sending.is_empty()
            || view.shell.busy
            || view.launch.creating
            || view.launch.handoff.is_some()
            || view.launch.resuming.is_some()
            || view.workspace.file_save.is_loading()
            || view.sessions.upload.is_loading();
        let started = !extras.sent_here.is_empty()
            || extras.answer_submission.is_some()
            || self.decision_out()
            || extras.upload_out
            || !extras.uploads.is_empty()
            || extras.resume_out.is_some()
            || !extras.resumed.is_empty()
            || !extras.background.is_empty()
            || self.review_out()
            || self.resuming.is_some()
            || self.spawn_pending;
        waits || started
    }

    /// Before the window goes: every other chat's editor asks about its
    /// unsaved edits, one at a time. `false` while one does.
    pub(in crate::ui) fn confirm_beside(
        &mut self,
        mut ask: impl FnMut(&mut Workspace, &mut Window, &mut Context<Workspace>) -> bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.split.asking = None;
        for side in &self.split.chats {
            let own = side.window.as_ref().map(|window| window.handle);
            let asks = match own {
                Some(own) => own.update(cx, |_, window, cx| {
                    let asks = side.chat.update(cx, |chat, cx| !ask(chat, window, cx));
                    if asks {
                        window.activate_window();
                    }
                    asks
                }),
                None => Ok(side.chat.update(cx, |chat, cx| !ask(chat, window, cx))),
            };
            if asks.unwrap_or_else(|_| side.chat.read(cx).has_unsaved_edits(cx)) {
                if own.is_some() {
                    return false;
                }
                self.split.asking = Some(side.session.clone());
                self.new_session = false;
                self.screen = Screen::Conversation;
                cx.notify();
                return false;
            }
        }
        true
    }

    /// The chats' room, and what the window does about it: before anything
    /// is drawn.
    pub(in crate::ui) fn settle_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let asking = self.split.asking.clone();
        if let Some(session) = asking {
            let mut chats = self.split.chats.iter().filter(|s| s.session == session);
            if !chats.any(|s| s.chat.read(cx).asks_about_edits(cx)) {
                self.split.asking = None;
                // What was drawn for it is not this split.
                let this = cx.entity().downgrade();
                window.defer(cx, move |_, cx| {
                    let _ = this.update(cx, |_, cx| cx.notify());
                });
            }
        }
        if self.resting && self.open_split().is_none() {
            // The split was left by a command: this is the window's chat again.
            let this = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    if this.open_split().is_none() {
                        this.wake(window, cx);
                    }
                });
            });
        }
        self.settle_rail(window);
        self.follow_panel_focus(window, cx);
        let showing = self.split_showing();
        if !showing && self.split.asking.is_none() {
            if std::mem::take(&mut self.split.shares_room) {
                self.chat_room = None;
            }
            self.split.slots.clear();
        }
        let alone = showing && self.split_fit(window) == Fit::One;
        let active = self.open_split().and_then(Split::active).map(str::to_owned);
        let page = self.split.page.clone();
        let drawn = |session: &str| match &page {
            Some(page) => page == session,
            None => !alone || active.as_deref() == Some(session),
        };
        let home = match &self.split.home {
            Some(home) if showing => drawn(home),
            None if showing => false,
            _ => true,
        };
        let on = home && !self.resting;
        if std::mem::replace(&mut self.on_screen, on) != on && on {
            // Not while drawing: it may ask the hub something.
            let this = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                let _ = this.update(cx, |this, cx| this.mark_viewed_seen(window, cx));
            });
        }
        let room = self.window_dock(window);
        for side in &self.split.chats {
            // One off the screen has no part in the window: when its editor
            // asks, that is over the chat.
            let offered = room.filter(|_| side.beside());
            let was = side.chat.read(cx).panel.offered;
            if was != offered {
                // Its panel is drawn after this; the chat itself changes
                // only when the panel comes over it, or leaves it.
                side.chat.update(cx, |chat, _| chat.panel.offered = offered);
                if was.is_some() != offered.is_some() {
                    let chat = side.chat.downgrade();
                    window.defer(cx, move |_, cx| {
                        let _ = chat.update(cx, |_, cx| cx.notify());
                    });
                }
            }
            let asks = self.split.asking.as_ref() == Some(&side.session);
            let on =
                asks || side.window.is_some() || showing && !side.resting && drawn(&side.session);
            if side.chat.read(cx).on_screen != on {
                let chat = side.chat.downgrade();
                window.defer(cx, move |window, cx| {
                    let _ = chat.update(cx, |chat, cx| {
                        chat.on_screen = on;
                        chat.mark_viewed_seen(window, cx);
                        // Its browser is only read while it is seen.
                        cx.notify();
                        chat.follow_browser(window, cx);
                    });
                });
            }
        }
    }

    /// The sidebar gives way to its rail when that is what lets the chats
    /// fit, and comes back after. Decided once for each size and split: the
    /// user's own choice stands.
    fn settle_rail(&mut self, window: &Window) {
        let split = self.open_split();
        let count = split.map_or(0, |split| split.chats.len());
        let size = window.viewport_size();
        let width = unzoom(size.width);
        let key = (split.map(|split| split.id), count, width as u32);
        if self.portrait(window) || self.split.railed_for == Some(key) {
            return;
        }
        let need = MIN_WIDTH * count as f32;
        let full = width - self.sidebar_width(width) - 8.;
        let rail = width - shell::portrait::RAIL_WIDTH - 8.;
        let gives_way = count > 1 && full < need && rail >= need;
        if gives_way && !self.sidebar_collapsed {
            self.sidebar_collapsed = true;
            self.split.railed = true;
        } else if !gives_way && std::mem::take(&mut self.split.railed) {
            self.sidebar_collapsed = false;
        }
        self.split.railed_for = Some(key);
    }

    fn sidebar_width(&self, width: f32) -> f32 {
        wks_native::shell::navigation::sidebar_width(self.settings.sidebar_width, width)
    }

    /// How many chats share the row the side panel would dock in.
    pub(in crate::ui) fn chats_in_row(&self) -> usize {
        match self.split_showing() && self.split.page.is_none() {
            true => self.open_split().map_or(1, |split| split.chats.len()),
            false => 1,
        }
    }

    fn split_fit(&self, window: &Window) -> Fit {
        let Some(split) = self.open_split().filter(|_| self.split.page.is_none()) else {
            return Fit::One;
        };
        let size = self.split.room.unwrap_or_else(|| {
            let size = window.viewport_size();
            let gone = px(self.sidebar_footprint(unzoom(size.width)));
            gpui::size(size.width - gone, size.height)
        });
        let split = self.split.drag.as_ref().map_or(split, |drag| &drag.split);
        split.fit(
            unzoom(size.width),
            unzoom(size.height),
            self.portrait(window),
        )
    }

    /// The conversation's place, shared by the chats of the open split.
    pub(in crate::ui) fn render_split(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        if self.split.asking.is_none() && !self.split_showing() {
            return None;
        }
        let asking = self.covering().cloned();
        let split = self.open_split().cloned();
        let fit = match (&asking, &split) {
            (None, Some(_)) => self.split_fit(window),
            _ => Fit::One,
        };
        let tall = matches!(fit, Fit::Stacked(_));
        let (chats, sizes) = match (&fit, split, asking) {
            (Fit::Beside(sizes) | Fit::Stacked(sizes), Some(split), None) => {
                (split.chats, sizes.clone())
            }
            (_, _, Some(asking)) => (vec![asking], vec![0.]),
            (_, Some(split), _) => (
                split.active().map(str::to_owned).into_iter().collect(),
                vec![0.],
            ),
            _ => return None,
        };
        self.split.slots.retain(|id, _| chats.contains(id));
        let strip = (fit == Fit::One)
            .then(|| self.render_split_strip(cx))
            .flatten();
        let last = chats.len() - 1;
        let mut columns = Vec::new();
        for (ix, session) in chats.into_iter().enumerate() {
            let column = div()
                .debug_selector({
                    let session = session.clone();
                    move || format!("split-chat-{session}")
                })
                .relative()
                .min_w_0()
                .min_h_0()
                .flex()
                // The last takes what rounding leaves.
                .map(|d| match (ix == last, tall) {
                    (true, _) => d.flex_1(),
                    (false, true) => d.flex_shrink_0().h(px(sizes[ix])),
                    (false, false) => d.flex_shrink_0().w(px(sizes[ix])),
                });
            columns.push(if self.split.home.as_ref() == Some(&session) {
                let (narrow, compact) = self.chat_fit(window);
                column
                    .capture_any_mouse_down(
                        cx.listener(move |this, _, window, cx| {
                            this.click_chat(&session, window, cx)
                        }),
                    )
                    .child(match self.render_browser_in_place(window, cx) {
                        Some(browser) => browser,
                        None => self
                            .render_conversation(narrow, compact, window, cx)
                            .into_any_element(),
                    })
                    .child(chrome::measure(
                        cx.entity().downgrade(),
                        |this: &mut Self, bounds, _| {
                            if !this.split_showing() {
                                return false;
                            }
                            this.split.shares_room = true;
                            this.chat_room.replace(bounds) != Some(bounds)
                        },
                    ))
            } else {
                column.child(chrome::measure(
                    cx.entity().downgrade(),
                    move |this: &mut Self, bounds, _| {
                        this.split.slots.insert(session, bounds) != Some(bounds)
                    },
                ))
            });
        }
        let row = div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .when(tall, |d| d.flex_col())
            .child(chrome::measure(
                cx.entity().downgrade(),
                |this: &mut Self, bounds, _| {
                    let size = Some(bounds.size);
                    std::mem::replace(&mut this.split.room, size) != size
                },
            ))
            .children(columns);
        Some(
            div()
                .debug_selector(|| "split".into())
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .children(strip)
                .child(row)
                .into_any_element(),
        )
    }

    /// The names of the split's chats, when only one of them fits.
    fn render_split_strip(&self, cx: &mut Context<Self>) -> Option<Div> {
        let split = self.open_split().filter(|_| self.covering().is_none())?;
        let p = self.palette();
        let names = split.chats.iter().enumerate().map(|(ix, id)| {
            let session = self
                .view
                .sessions
                .roster
                .iter()
                .find(|s| s.id.as_str() == id);
            let name = session.map_or_else(|| "Session".into(), |s| self.session_title(s));
            let id = id.clone();
            let active = ix == split.active;
            chrome::interactive_control(div().id(("split-tab", ix)), p, true)
                .debug_selector(move || format!("split-tab-{ix}"))
                .flex_1()
                .min_w_0()
                .h(px(control::HEIGHT_SM))
                .px_2()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(p.control_radius))
                .text_size(px(scale::META))
                .text_color(rgb(if active { p.text } else { p.muted }))
                .when(active, |d| d.bg(chrome::tonal(p, alpha::TONE)))
                .child(div().truncate().child(name))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.use_chat(&id, cx);
                    this.focus_active(window, cx);
                }))
        });
        Some(
            div()
                .debug_selector(|| "split-strip".into())
                .h(px(STRIP_HEIGHT))
                .flex_shrink_0()
                .px_2()
                .flex()
                .items_center()
                .gap_1()
                // The window's own buttons sit at the end of this row.
                .when(chrome::custom_caption(), |d| {
                    d.pr(px(chrome::CAPTION_WIDTH))
                })
                .children(names),
        )
    }

    /// The chats that have workspaces of their own, over their slots, with
    /// the line of the one in use and the dividers between them.
    pub(in crate::ui) fn render_beside(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let origin = self.terminal.origin;
        let over = |bounds: Bounds<Pixels>| {
            div()
                .absolute()
                .left(bounds.origin.x - origin.x)
                .top(bounds.origin.y - origin.y)
                .w(bounds.size.width)
                .h(bounds.size.height)
        };
        if self.split.asking.is_none() && !self.split_showing() {
            return Vec::new();
        }
        let asking = self.covering();
        let p = self.palette();
        let mut drawn: Vec<gpui::AnyElement> = Vec::new();
        for side in &self.split.chats {
            let wanted = match asking {
                Some(asking) => *asking == side.session,
                None => side.beside(),
            };
            let Some(bounds) = self.split.slots.get(&side.session).filter(|_| wanted) else {
                continue;
            };
            // It fits its parts to this from the first time it is drawn there:
            // a view that moves or changes size is drawn anew.
            side.chat
                .update(cx, |chat, _| chat.chat_room = Some(*bounds));
            let session = side.session.clone();
            let style = gpui::StyleRefinement::default().size_full();
            drawn.push(
                over(*bounds)
                    .overflow_hidden()
                    .capture_any_mouse_down(
                        cx.listener(move |this, _, window, cx| {
                            this.click_chat(&session, window, cx)
                        }),
                    )
                    .child(gpui::AnyView::from(side.chat.clone()).cached(style))
                    .into_any_element(),
            );
        }
        // One alone needs no line.
        let several = asking.is_none() && self.split_fit(window) != Fit::One;
        let Some(split) = self.open_split().filter(|_| several) else {
            return drawn;
        };
        let place = |id: &String| match self.split.home.as_ref() == Some(id) {
            true => self.chat_room,
            false => self.split.slots.get(id).copied(),
        };
        let places: Vec<_> = split.chats.iter().map(place).collect();
        // Once all of them are measured.
        let Some(places) = places.into_iter().collect::<Option<Vec<_>>>() else {
            return drawn;
        };
        if let Some(bounds) = places.get(split.active) {
            drawn.push(
                over(*bounds)
                    .h(px(ACTIVE_LINE))
                    .bg(rgb(p.accent))
                    .debug_selector(|| "split-active".into())
                    .into_any_element(),
            );
        }
        for (ix, pair) in places.windows(2).enumerate() {
            let tall = pair[1].origin.y > pair[0].origin.y;
            drawn.push(self.render_divider(ix, pair[1], tall, &over, cx));
        }
        drawn
    }

    /// The edge before the chat at `next`: drag it to share the room
    /// otherwise, double-click it to share it evenly.
    fn render_divider(
        &self,
        ix: usize,
        next: Bounds<Pixels>,
        tall: bool,
        over: &dyn Fn(Bounds<Pixels>) -> Div,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let p = self.palette();
        let reach = px(DIVIDER_REACH);
        let mut grip = next;
        if tall {
            grip.origin.y -= reach;
            grip.size.height = reach * 2.;
        } else {
            grip.origin.x -= reach;
            grip.size.width = reach * 2.;
        }
        let dragging = self.split.drag.is_some();
        let line = div().absolute().bg(rgb(p.border)).map(|d| match tall {
            true => d.left_0().right_0().top(reach).h(gpui::px(1.)),
            false => d.top_0().bottom_0().left(reach).w(gpui::px(1.)),
        });
        let entity = cx.entity().downgrade();
        over(grip)
            .id(("split-divider", ix))
            .debug_selector(move || format!("split-divider-{ix}"))
            .occlude()
            .cursor(match tall {
                true => gpui::CursorStyle::ResizeUpDown,
                false => gpui::CursorStyle::ResizeLeftRight,
            })
            .child(line)
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    let fit = this.split_fit(window);
                    let Some(split) = this.split.saved.shown_mut() else {
                        return;
                    };
                    if event.click_count == 2 {
                        split.even();
                        this.split.drag = None;
                        this.save_splits();
                    } else {
                        let from = match tall {
                            true => event.position.y,
                            false => event.position.x,
                        };
                        // From what is drawn, which the least width may have
                        // made other than the kept shares.
                        let mut drawn = split.clone();
                        if let Fit::Beside(sizes) | Fit::Stacked(sizes) = fit {
                            let whole: f32 = sizes.iter().sum();
                            drawn.shares = sizes.iter().map(|size| size / whole).collect();
                        }
                        this.split.drag = Some(Drag {
                            ix,
                            from,
                            start: drawn.clone(),
                            split: drawn,
                            moved: false,
                        });
                    }
                    cx.notify();
                }),
            )
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        if !dragging {
                            return;
                        }
                        let moving = entity.clone();
                        window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, _, cx| {
                            if phase.capture() {
                                let _ = moving.update(cx, |this, cx| {
                                    let at = match tall {
                                        true => event.position.y,
                                        false => event.position.x,
                                    };
                                    this.drag_divider(ix, at, tall, cx)
                                });
                            }
                        });
                        let releasing = entity.clone();
                        window.on_mouse_event(move |_: &gpui::MouseUpEvent, phase, _, cx| {
                            if phase.capture() {
                                let _ = releasing.update(cx, |this, cx| this.drop_divider(cx));
                            }
                        });
                    },
                )
                .absolute()
                .size_0(),
            )
            .into_any_element()
    }

    fn drag_divider(&mut self, ix: usize, at: Pixels, tall: bool, cx: &mut Context<Self>) {
        let Some(room) = self.split.room else {
            return;
        };
        let (room, least) = match tall {
            true => (room.height, MIN_HEIGHT),
            false => (room.width, MIN_WIDTH),
        };
        let Some(drag) = self.split.drag.as_mut().filter(|drag| drag.ix == ix) else {
            return;
        };
        if room <= gpui::px(0.) {
            return;
        }
        let mut split = drag.start.clone();
        drag.moved = true;
        split.drag(ix, (at - drag.from) / room, least / unzoom(room));
        drag.split = split;
        cx.stop_propagation();
        cx.notify();
    }

    fn drop_divider(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.split.drag.take() else {
            return;
        };
        if let Some(split) = self.split.saved.shown_mut().filter(|_| drag.moved) {
            split.shares = drag.split.shares;
        }
        self.save_splits();
        cx.stop_propagation();
        cx.notify();
    }

    /// Close this chat, in its corner.
    pub(in crate::ui) fn render_leave_split(&self, cx: &mut Context<Self>) -> impl IntoElement {
        self.icon_button("leave-split", "Close this chat here", IconName::Close, true)
            .debug_selector(|| "leave-split".into())
            .on_click(cx.listener(|this, _, window, cx| this.leave_split(window, cx)))
    }

    /// The other chats of this window, on screen or finishing.
    pub(in crate::ui) fn chats_beside(&self) -> Vec<(String, Entity<Workspace>, bool)> {
        let chats = self.split.chats.iter();
        chats
            .map(|side| (side.session.clone(), side.chat.clone(), side.resting))
            .collect()
    }

    /// This hub's splits.
    pub(in crate::ui) fn kept_splits(&self) -> &Splits {
        &self.split.saved
    }
}

fn selected_is(view: &View, session: &str) -> bool {
    view.sessions
        .selected
        .as_ref()
        .is_some_and(|id| id.as_str() == session)
}

impl Workspace {
    /// The keyboard is in the file of a chat beside the window's own, or that
    /// covers the chat in use: no key is the window's then.
    pub(in crate::ui) fn side_viewer_owns_keys(&self, window: &Window, cx: &App) -> bool {
        let mut chats = self.split.chats.iter();
        chats.any(|side| side.beside() && side.chat.read(cx).viewer_owns_keys(window, cx))
    }
}
