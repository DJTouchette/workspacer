//! A chat beside the first one, in the same window.
//!
//! Each extra chat is a [`Workspace`] of its own, with its own connection,
//! that draws only its conversation. The window has one other workspace, the
//! one that has always been there, and what belongs to the machine or to the
//! window stays with that one:
//!
//! | A side chat owns                          | The window's workspace owns              |
//! |-------------------------------------------|------------------------------------------|
//! | its conversation, composer and scrolling  | the sidebar, its lists and menus         |
//! | its cards, answers and message queue      | settings, themes, fonts and their files  |
//! | its session's own pages (`Screen::of_session`) | every other page, New session       |
//! | the menus opened from its messages        | the palette, usage, quitting, updates    |
//! | what it read and marked seen              | alerts and the hub's requests to the app |
//! | its file, browser and tasks               | the one place beside the chats for them  |
//! | its docked terminal's view                | which shell belongs to which session     |
//! | the turn times of the session it shows    | the turn times of every other session    |
//! | the text in its composer                  | writing down all that is not sent        |
//!
//! A session is shown in one chat at a time; what is typed for it is in the
//! window's one store ([`sessions::unsent`]), whichever chat that is.
//!
//! One of them can have a window to itself ([`super::chat_window`]); all of
//! this holds for it too.
//!
//! A side chat that needs one of those asks with [`Workspace::ask_window`].
//! It never updates the window's workspace directly: that one may be in the
//! middle of drawing or updating this very chat.
use super::*;
use wks_native::shell::navigation::Settings;

/// What a workspace is in its window.
pub(in crate::ui) enum Role {
    /// The window's own: the sidebar, the pages and the first chat.
    Window,
    /// A chat beside that one.
    SideChat {
        owner: gpui::WeakEntity<Workspace>,
        /// The window's queue of finished turns to write: one queue, so two
        /// chats never write the same file at once.
        saves: timing::SaveQueue,
        /// What is typed and not sent, one store for the window.
        unsent: sessions::unsent::Store,
    },
}

/// How the window looks and what it is connected to, which every chat in it
/// follows.
pub(in crate::ui) struct Shared {
    settings: Settings,
    settings_path: Option<std::path::PathBuf>,
    project_scope: String,
    appearance: Appearance,
    palette: Option<Palette>,
    saves: timing::SaveQueue,
    unsent: sessions::unsent::Store,
    shells: sessions::shells::Known,
    browser_windows: browser::Windows,
}

impl Screen {
    /// The page is about the open session, so a side chat shows it itself.
    pub(in crate::ui) fn of_session(self) -> bool {
        match self {
            Self::Conversation
            | Self::Changes
            | Self::History
            | Self::Session
            | Self::Model
            | Self::Handoff
            | Self::PullRequest => true,
            Self::Projects
            | Self::Settings
            | Self::DesignSystem
            | Self::Recent
            | Self::Jobs
            | Self::Hosts
            | Self::Servers
            | Self::Setup
            | Self::PullRequests
            | Self::Tickets => false,
        }
    }
}

impl Workspace {
    /// A chat beside `window_owner`'s, over a connection of its own.
    pub(in crate::ui) fn new_side_chat(
        window_owner: &Entity<Workspace>,
        shared: Shared,
        controller: Controller,
        demo: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let role = Role::SideChat {
            owner: window_owner.downgrade(),
            saves: shared.saves.clone(),
            unsent: shared.unsent.clone(),
        };
        let mut chat = Self::build(controller, demo, role, window, cx);
        chat.follow_window(shared, cx);
        chat.take_draft(window, cx);
        chat.focus_watch
            .push(cx.observe(window_owner, |this, owner, cx| {
                let owner = owner.read(cx);
                if !owner.shares(this) {
                    let shared = owner.shared();
                    this.follow_window(shared, cx);
                }
            }));
        chat
    }

    /// Count `chat` as one of this window's: what is typed in it is never for
    /// the first chat.
    pub(in crate::ui) fn adopt_side_chat(
        &mut self,
        chat: &Entity<Workspace>,
        cx: &mut Context<Self>,
    ) {
        self.side_chats.retain(|chat| chat.upgrade().is_some());
        self.side_chats.push(chat.downgrade());
        // From now on another chat may show what this one has shown.
        self.mirror_unsent(cx);
        let shown = self.view.sessions.selected.clone();
        self.drop_async_drafts(shown.as_ref().map(|id| id.as_str()));
    }

    /// Whether this workspace is the one that writes down `session`'s
    /// finished turns: a side chat does for the session it shows, the window
    /// for every other.
    pub(in crate::ui) fn keeps_turns_of(&self, session: &str, view: &View, cx: &App) -> bool {
        if !self.owns_window() {
            return view.is_selected(session);
        }
        !self
            .side_chats
            .iter()
            .filter_map(|chat| chat.upgrade())
            .any(|chat| {
                let view = &chat.read(cx).view;
                // One whose connection is down does not see the turn end.
                view.shell.connected && view.is_selected(session)
            })
    }

    /// The keyboard is in one of this window's side chats.
    pub(in crate::ui) fn side_chat_focused(&self, window: &Window, cx: &App) -> bool {
        self.side_chats
            .iter()
            .filter_map(|chat| chat.upgrade())
            .any(|chat| chat.read(cx).keyboard_inside(window, cx))
    }

    /// This chat may put the keyboard where it needs it: it is on screen,
    /// and the user is not in another chat of the window.
    pub(in crate::ui) fn has_keyboard(&self, window: &Window, cx: &App) -> bool {
        !self.resting
            && match self.owns_window() {
                true => !self.side_chat_focused(window, cx),
                false => self.keyboard_inside(window, cx),
            }
    }

    /// The keyboard is in another chat of the window.
    pub(in crate::ui) fn keyboard_elsewhere(&self, window: &Window, cx: &App) -> bool {
        match self.owns_window() {
            true => self.side_chat_focused(window, cx),
            false => window.focused(cx).is_some() && !self.keyboard_inside(window, cx),
        }
    }

    /// A file open here may take the keyboard. Side by side it is over its own
    /// chat alone: the sidebar and the switcher keep theirs.
    pub(in crate::ui) fn sheet_has_keyboard(&self, window: &Window, cx: &App) -> bool {
        if !self.owns_window() || !self.split_showing() {
            return self.has_keyboard(window, cx);
        }
        let in_chat = self.viewer_has_focus(window, cx)
            || self.terminal_has_focus(window, cx)
            || self.composer.read(cx).focus_handle(cx).is_focused(window);
        let nowhere = self.focus.is_focused(window) || window.focused(cx).is_none();
        in_chat || nowhere && !self.side_in_use()
    }

    /// This workspace is the window's own, not a side chat.
    pub(in crate::ui) fn owns_window(&self) -> bool {
        matches!(self.role, Role::Window)
    }

    pub(in crate::ui) fn shared(&self) -> Shared {
        Shared {
            settings: self.settings.clone(),
            settings_path: self.settings_path.clone(),
            project_scope: self.project_scope.clone(),
            appearance: self.appearance,
            palette: self.palette_override,
            saves: self.timing_saves.clone(),
            unsent: self.unsent.clone(),
            shells: self.known_shells().clone(),
            browser_windows: self.browser.windows.clone(),
        }
    }

    /// `chat` already has everything this workspace shares. Asked on every
    /// change of this one, so it copies nothing.
    fn shares(&self, chat: &Self) -> bool {
        self.appearance == chat.appearance
            && self.palette_override == chat.palette_override
            && self.settings == chat.settings
            && self.settings_path == chat.settings_path
            && self.project_scope == chat.project_scope
            && self.known_shells() == chat.known_shells()
    }

    fn follow_window(&mut self, shared: Shared, cx: &mut Context<Self>) {
        self.settings = shared.settings;
        self.settings_path = shared.settings_path;
        self.project_scope = shared.project_scope;
        self.appearance = shared.appearance;
        self.palette_override = shared.palette;
        self.browser.windows = shared.browser_windows;
        self.load_review_comments();
        self.follow_shells(shared.shells, cx);
        // Text size, fonts and folding all change the height of rows.
        self.remeasure_chat();
        // A popped-out file or terminal draws in a window of its own.
        self.refresh_popout(cx);
        self.refresh_terminals(cx);
        cx.notify();
    }

    /// Have the window's workspace do `act`, once this update is over.
    /// `false`, with nothing done, when this is that workspace.
    pub(in crate::ui) fn ask_window(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) -> bool {
        let Role::SideChat { owner, .. } = &self.role else {
            return false;
        };
        let owner = owner.clone();
        if let Some(main) = self.main_from_own_window() {
            // What it does is seen there.
            cx.defer(move |cx| {
                let _ = main.update(cx, |_, window, cx| {
                    window.activate_window();
                    owner.update(cx, |owner, cx| act(owner, window, cx))
                });
            });
            return true;
        }
        window.defer(cx, move |window, cx| {
            let _ = owner.update(cx, |owner, cx| act(owner, window, cx));
        });
        true
    }

    /// [`Self::ask_window`] for what is not looked at: a chat in a window of
    /// its own stays in front.
    pub(in crate::ui) fn tell_window(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) -> bool {
        let (Some(main), Role::SideChat { owner, .. }) = (self.main_from_own_window(), &self.role)
        else {
            return self.ask_window(window, cx, act);
        };
        let owner = owner.clone();
        cx.defer(move |cx| {
            let _ = main.update(cx, |_, window, cx| {
                owner.update(cx, |owner, cx| act(owner, window, cx))
            });
        });
        true
    }

    /// Hand a changed setting to the window's workspace, which saves it.
    /// All of them go: this chat's others are the window's as of the last
    /// effect, and nothing else changes them before the deferred call runs.
    /// `false` when this is that workspace.
    pub(in crate::ui) fn hand_over_settings(&self, cx: &mut Context<Self>) -> bool {
        let Role::SideChat { owner, .. } = &self.role else {
            return false;
        };
        let (owner, settings) = (owner.clone(), self.settings.clone());
        cx.defer(move |cx| {
            let _ = owner.update(cx, |owner, cx| {
                owner.settings = settings;
                owner.save_settings(cx);
            });
        });
        true
    }

    /// Everything a side chat draws: its conversation, or a page about its
    /// session in the conversation's place.
    pub(in crate::ui) fn render_side_chat(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        self.sync_marks(cx);
        let content = match self.screen {
            Screen::Changes => self.render_review(window, cx).into_any_element(),
            Screen::Conversation => self.render_browser_in_place(window, cx).unwrap_or_else(|| {
                let (narrow, compact) = self.chat_fit(window);
                self.render_conversation(narrow, compact, window, cx)
                    .into_any_element()
            }),
            _ => self.render_feature(window, cx).into_any_element(),
        };
        let chat = div()
            .debug_selector(|| "side-chat".into())
            .size_full()
            .flex()
            .child(content);
        if !self.in_own_window() {
            // What is docked is drawn by the window, beside all the chats.
            return chat.into_any_element();
        }
        let portrait = self.portrait(window);
        div()
            .size_full()
            .flex()
            .when(portrait, |d| d.flex_col())
            .child(div().flex_1().min_w_0().min_h_0().child(chat))
            .children(self.render_docked(window, cx))
            .into_any_element()
    }
}
