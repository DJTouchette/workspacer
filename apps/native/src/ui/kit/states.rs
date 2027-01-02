//! Honest loading and recovery feedback; actions reuse the controller contracts.
use super::*;

pub(in crate::ui) struct ConnectionCopy {
    pub label: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub animated: bool,
}

/// How the embedded backend's thread reports a start (or run) that ended in
/// an error (`embedded::EmbeddedBackend::start`).
pub(in crate::ui) const BACKEND_FAILED: &str = "Backend failed: ";

impl Workspace {
    /// Why the local backend stopped, when it stopped on an error: its own
    /// words (a refused identity, a locked database), which say what to do.
    pub(in crate::ui) fn backend_failure(&self) -> Option<&str> {
        (!self.view.shell.connected && self.extras.local_paths)
            .then(|| self.view.shell.notice.strip_prefix(BACKEND_FAILED))
            .flatten()
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
    }

    pub(in crate::ui) fn connection_copy(&self) -> ConnectionCopy {
        let (label, title, description, animated) = if self.view.shell.connected {
            (
                "Connected",
                "Workspace connected",
                "Your sessions are up to date.",
                false,
            )
        } else if self.view.shell.power_paused {
            (
                "Paused",
                "Connection paused",
                if self.view.shell.can_resume_power_pause {
                    "Reconnect when you’re ready. This may wake the workspace."
                } else {
                    "Restart the local workspace through its owning host when you’re ready."
                },
                false,
            )
        } else if self.backend_failure().is_some() && !self.has_connected {
            (
                "Couldn’t start",
                "Workspace couldn’t start",
                "The local workspace stopped before it was ready. Fix the problem below, then restart the app.",
                false,
            )
        } else if self.backend_failure().is_some() {
            (
                "Stopped",
                "Workspace stopped",
                "The local workspace stopped on an error. Fix the problem below, then restart the app.",
                false,
            )
        } else if self.extras.local_paths {
            if self.extras.hub_service && self.has_connected {
                (
                    "Reconnecting…",
                    "Reconnecting to your workspace",
                    "Its hub is a service that starts again by itself. If you stopped it, run `workspacer service start`. If you removed it, restart the app.",
                    true,
                )
            } else if self.view.shell.notice.is_empty()
                || self.view.shell.notice.starts_with("Starting Rust backend")
            {
                (
                    "Starting…",
                    "Starting your workspace",
                    "Preparing your local workspace. Sessions will appear when it’s ready.",
                    true,
                )
            } else {
                (
                    "Unavailable",
                    "Workspace unavailable",
                    "The local workspace could not stay connected. Restart the app to try again.",
                    false,
                )
            }
        } else if self.has_connected {
            (
                "Reconnecting…",
                "Reconnecting to your workspace",
                "We’ll reconnect automatically. Your draft and saved conversation remain here.",
                true,
            )
        } else if self.start_local_offer().is_some() {
            (
                "Not running",
                "Workspacer isn’t running",
                "Nothing is running on this computer to connect to yet. Start it here, or run “workspacer serve”: this window connects by itself.",
                false,
            )
        } else {
            (
                "Connecting…",
                "Connecting to your workspace",
                "Waiting for the workspace to connect. Check that it’s running and reachable.",
                true,
            )
        };
        ConnectionCopy {
            label,
            title,
            description,
            animated,
        }
    }

    fn wake_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        self.primary_button("wake-workspace", "Reconnect and wake", true)
            .debug_selector(|| "wake-workspace".into())
            .on_click(cx.listener(|this, _, _, cx| this.command(Command::Refresh, cx)))
    }

    pub(in crate::ui) fn render_connection_banner(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let copy = self.connection_copy();
        div()
            .debug_selector(|| "connection-banner".into())
            .occlude()
            .rounded(px(p.panel_radius))
            .bg(rgb(p.surface))
            .p_2()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .text_size(px(scale::META))
            .child(if copy.animated {
                brand_spinner(12., p)
            } else {
                status_dot(p.warning)
            })
            .child(
                div().flex_1().min_w_0().child(copy.title).child(
                    div()
                        .text_size(px(scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child(copy.description),
                ),
            )
            .when(
                self.view.shell.power_paused && self.view.shell.can_resume_power_pause,
                |d| d.child(self.wake_button(cx)),
            )
    }

    /// The requested-session state the empty pane shows ahead of every
    /// other, if any.
    fn requested_session_state(&self) -> Option<&'static str> {
        if self.requested_session.is_none() {
            None
        } else if self.local_notice.starts_with("Opening requested session ") {
            Some("state-requested-session-loading")
        } else if self.local_notice.starts_with("Requested session ") {
            Some("state-requested-session")
        } else {
            None
        }
    }

    /// The pane shows only the children's work: nothing of the session's
    /// own yet, and agents of its not anchored to any row.
    pub(in crate::ui) fn shows_only_children(&self) -> bool {
        self.view.conversation.transcript.rows.is_empty()
            && self.view.sessions.child.is_none()
            && !self.child_ui.agents.unanchored.is_empty()
    }

    /// The pane shows the connection state (`state-connection`), which
    /// spells a backend failure out in full (`backend-failure`): the
    /// conversation is empty (and no thread is starting, which takes a
    /// connection), nothing but children's work shows, and no requested
    /// session's state comes first.
    pub(in crate::ui) fn shows_connection_state(&self) -> bool {
        self.view.conversation.transcript.rows.is_empty()
            && !self.shows_only_children()
            && self.requested_session_state().is_none()
            && !self.view.shell.connected
    }

    pub(in crate::ui) fn render_empty_state(
        &self,
        compact: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette();
        let copy = self.connection_copy();
        let conversation_error = self.view.shell.connected
            && self
                .view
                .shell
                .notice
                .starts_with("Conversation unavailable:");
        let workspace_error = self.view.shell.connected
            && self.view.sessions.selected.is_none()
            && self.view.shell.notice.starts_with("Sessions unavailable:")
            && !self.view.sessions.loading;
        let requested = self.requested_session_state();
        let (key, title, description, animated) = if requested
            == Some("state-requested-session-loading")
        {
            (
                "state-requested-session-loading",
                "Opening requested session",
                "Fetching this session’s messages.",
                true,
            )
        } else if requested == Some("state-requested-session") {
            (
                "state-requested-session",
                "Requested session unavailable",
                "Refresh the session list to check for this session, or start a new session.",
                false,
            )
        } else if !self.view.shell.connected {
            (
                "state-connection",
                copy.title,
                copy.description,
                copy.animated,
            )
        } else if self.view.conversation.loading {
            (
                "state-conversation-loading",
                "Loading conversation",
                "Fetching this session’s messages. Your draft stays here while we load.",
                true,
            )
        } else if self.view.sessions.loading && self.view.sessions.roster.is_empty() {
            (
                "state-sessions-loading",
                "Loading your sessions",
                "Checking your workspace for existing sessions.",
                true,
            )
        } else if conversation_error {
            (
                "state-conversation-error",
                "Conversation unavailable",
                "We couldn’t load this conversation. Retry to fetch its messages again.",
                false,
            )
        } else if workspace_error {
            (
                "state-workspace-error",
                "Workspace needs attention",
                "We couldn’t complete the workspace request. Refresh to check your sessions again.",
                false,
            )
        } else if self.view.sessions.child.is_some() {
            (
                "state-child-empty",
                "No subagent messages yet",
                "Its transcript appears here as it works.",
                false,
            )
        } else if let Some(stopped) = self.selected_session().filter(|s| s.stopped()) {
            // The pane says what the list says: Paused, Ended, or that it
            // could not start.
            if self.lost_folder(stopped).is_some() {
                (
                    "state-session-folder-gone",
                    "This session’s folder is gone",
                    "Choose below how to carry on.",
                    false,
                )
            } else if self.start_failed(stopped).is_some() {
                (
                    "state-session-not-started",
                    "This session couldn’t start",
                    "Nothing was sent. Send a message to start it again.",
                    false,
                )
            } else if self.deleted(stopped) {
                (
                    "state-session-deleted",
                    "This session was deleted",
                    "It is not in History any more. Start a new session to carry on.",
                    false,
                )
            } else if let Some(words) = self.empty_chat(stopped) {
                let (key, title) = if self.paused(stopped) {
                    ("state-session-paused", "This session is paused")
                } else {
                    ("state-session-ended", "This session has ended")
                };
                (key, title, words, false)
            } else if self.paused(stopped) {
                (
                    "state-session-paused",
                    "This session is paused",
                    "Send a message to pick it back up where it left off.",
                    false,
                )
            } else if self.nothing_to_resume(stopped) {
                (
                    "state-session-ended",
                    "This session has ended",
                    "It stopped before its first message, so there is no conversation to resume. Start a new session to carry on.",
                    false,
                )
            } else {
                (
                    "state-session-ended",
                    "This session has ended",
                    "Open session details to review its status or available resume options.",
                    false,
                )
            }
        } else if self.selected_session().is_some() {
            (
                "state-new-conversation",
                "Start a conversation",
                "Ask a question, explore your code, or describe what you want to build.",
                false,
            )
        } else if self.view.sessions.roster.is_empty() {
            (
                "state-no-sessions",
                "Your next idea starts here",
                "Start a session in one of your projects, or set up a provider first.",
                false,
            )
        } else {
            (
                "state-select-session",
                "Choose a conversation",
                "Select a session in the sidebar, or start a new session for your next task.",
                false,
            )
        };
        div()
            .id("empty-state-viewport")
            .flex_1()
            .min_h_0()
            .pt(self.header_bounds.size.height + px(12.))
            .pb(if self.view.sessions.selected.is_some() {
                self.dock_height() + px(12.)
            } else {
                px(20.)
            })
            .px_5()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .child(
                div()
                    .debug_selector(move || key.into())
                    .w_full()
                    .max_w(px(460.))
                    .py_3()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .size(px(if compact { 36. } else { 48. }))
                            .rounded(px(p.control_radius))
                            .bg(rgb(p.surface))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(if animated {
                                brand_spinner(24., p)
                            } else {
                                brand_mark(24., p)
                            }),
                    )
                    .child(
                        div()
                            .text_center()
                            .text_size(px(if compact { 20. } else { 24. }))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_center()
                            .text_size(px(scale::BODY))
                            .line_height(gpui::relative(1.5))
                            .text_color(rgb(p.muted))
                            .child(description),
                    )
                    .when_some(
                        (key == "state-connection")
                            .then(|| self.backend_failure())
                            .flatten()
                            .map(str::to_owned),
                        |d, reason| {
                            d.child(
                                div()
                                    .debug_selector(|| "backend-failure".into())
                                    .w_full()
                                    .rounded(px(p.control_radius))
                                    .bg(rgb(p.surface))
                                    .p_3()
                                    .text_size(px(scale::META))
                                    .line_height(gpui::relative(1.5))
                                    .text_color(rgb(p.error))
                                    .child(reason),
                            )
                        },
                    )
                    .when(
                        self.view.shell.power_paused && self.view.shell.can_resume_power_pause,
                        |d| d.child(self.wake_button(cx)),
                    )
                    .when(
                        key == "state-connection" && self.start_local_offer().is_some(),
                        |d| {
                            d.child(self.start_local_button(cx)).when_some(
                                self.start_local_offer().and_then(|o| o.failed.clone()),
                                |d, why| {
                                    d.child(
                                        div()
                                            .debug_selector(|| "start-local-failed".into())
                                            .text_size(px(scale::META))
                                            .text_color(rgb(p.error))
                                            .child(why),
                                    )
                                },
                            )
                        },
                    )
                    .when(
                        conversation_error
                            || workspace_error
                            || requested == Some("state-requested-session"),
                        |d| {
                            d.child(
                                self.primary_button("retry-empty", "Try again", true)
                                    .debug_selector(|| "retry-empty".into())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.command(Command::Refresh, cx)
                                    })),
                            )
                        },
                    )
                    .when(
                        self.view.shell.connected
                            && !self.view.conversation.loading
                            && !self.view.sessions.loading
                            && !conversation_error
                            && !workspace_error
                            && self.selected_session().is_none(),
                        |d| {
                            d.child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_center()
                                    .gap_2()
                                    .child(
                                        self.button("welcome-new", "Start a session", !self.demo)
                                            .debug_selector(|| "welcome-new".into())
                                            .when(!self.demo, |d| {
                                                d.on_click(cx.listener(|this, _, window, cx| {
                                                    this.show_new_session(window, cx)
                                                }))
                                            }),
                                    )
                                    .child(
                                        self.button("welcome-setup", "Set up a provider", true)
                                            .debug_selector(|| "welcome-setup".into())
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.open_feature(Screen::Setup, window, cx)
                                            })),
                                    ),
                            )
                        },
                    )
                    .when(
                        self.view.shell.connected
                            && !self.view.conversation.loading
                            && !self.view.sessions.loading
                            && self.selected_session().is_some_and(|s| !s.stopped())
                            && !conversation_error,
                        |d| {
                            d.child(
                                self.primary_button(
                                    "focus-first-message",
                                    "Write your first message",
                                    true,
                                )
                                .debug_selector(|| "focus-first-message".into())
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.composer
                                            .update(cx, |input, cx| input.focus(window, cx))
                                    },
                                )),
                            )
                        },
                    )
                    .when(
                        self.view.shell.connected
                            && !self.view.conversation.loading
                            && self.selected_session().is_some_and(Session::stopped),
                        |d| {
                            d.child(
                                self.button("empty-session-details", "Session details", true)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_feature(Screen::Session, window, cx)
                                    })),
                            )
                        },
                    ),
            )
    }
}
