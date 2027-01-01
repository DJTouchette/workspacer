//! Navigation requests are consumed only by the visible workspace. Unsupported
//! panes remain explicit; an event never substitutes an invisible backend job.
use super::*;
use wks_native::kernel::SessionId;
use wks_native::sessions::session::AlertKind;
use wks_native::shell::ui_requests::{Effect, Intent, TerminalRequest, effect};
#[derive(Default)]
pub(in crate::ui) struct UiState {
    seen: u64,
    warning: String,
    pub notice: String,
    /// The request's payload, pretty, for Copy.
    payload: Option<String>,
    guide: bool,
    /// Something the hub asked for that only the person may start.
    offer: Option<Offer>,
    /// An accepted command waiting for its session to be the selected one.
    pending_run: Option<(String, TerminalRequest)>,
}
/// A request shown with a button, never applied on receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Offer {
    Command(TerminalRequest),
    Page(String),
    /// The Jobs page, from a notice about a job.
    Jobs,
}
impl UiState {
    /// Say `notice` in the sidebar, with no request behind it.
    pub(in crate::ui) fn say(&mut self, notice: String) {
        self.notice = notice;
        self.payload = None;
        self.guide = false;
        self.offer = None;
    }
}
#[cfg(test)]
impl UiState {
    pub(in crate::ui) fn payload_for_test(&mut self, payload: serde_json::Value) {
        self.payload = wks_native::shell::ui_requests::copyable_payload(&payload);
    }
}
impl Workspace {
    pub(in crate::ui) fn apply_ui_requests(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The hub asks the app, not each chat in it.
        if !self.owns_window() {
            return;
        }
        if self.ui_bus.warning != self.view.shell.ui_request_warning {
            self.ui_bus.warning = self.view.shell.ui_request_warning.clone();
            if !self.ui_bus.warning.is_empty() {
                self.ui_bus.notice = self.ui_bus.warning.clone();
                self.ui_bus.payload = None;
                self.ui_bus.guide = false;
                self.ui_bus.offer = None;
            }
        }
        self.run_pending_command(window, cx);
        if self.spawn_pending || self.view.launch.creating {
            return;
        }
        let requests = self.view.shell.ui_requests.clone();
        for request in requests {
            if request.number <= self.ui_bus.seen {
                continue;
            }
            if let Err(error) = self
                .controller
                .command(Command::ConsumeUiRequest(request.number))
            {
                self.ui_bus.notice = error.to_string();
                break;
            }
            self.ui_bus.seen = request.number;
            let previous = (
                self.ui_bus.notice.clone(),
                self.ui_bus.payload.clone(),
                self.ui_bus.guide,
                self.ui_bus.offer.take(),
            );
            self.ui_bus.payload =
                wks_native::shell::ui_requests::copyable_payload(&request.payload);
            self.ui_bus.guide = matches!(&request.intent, Intent::OpenGuide)
                || matches!(&request.intent,Intent::RunAction{action,..} if action=="toggle-help");
            let action = effect(&request.intent);
            if self.requested_session.is_some()
                && !matches!(action, Effect::Unsupported(_) | Effect::Notify { .. })
                && !matches!(&action,Effect::FocusAgent(id) if Some(id)==self.requested_session.as_ref())
            {
                self.ui_bus.notice =
                    "This window is pinned to a session; the navigation request was not applied."
                        .into();
                continue;
            }
            self.ui_bus.notice.clear();
            match action {
                Effect::Unsupported(message) => self.ui_bus.notice = message,
                Effect::Notify {
                    title,
                    body,
                    session,
                    quiet,
                    jobs,
                } => {
                    self.ui_bus.offer = jobs.then_some(Offer::Jobs);
                    self.ui_bus.notice = match (title.trim(), body.trim()) {
                        (title, "") => title.to_owned(),
                        ("", body) => body.to_owned(),
                        (title, body) => format!("{title}: {body}"),
                    };
                    // The window already shows it while it has the user's
                    // attention; an OS notification is for when it does not.
                    if !quiet
                        && !window.is_window_active()
                        && self.alerts(AlertKind::Messages, &session)
                    {
                        super::features::post_attention_alerts(
                            vec![super::features::Alert {
                                title,
                                body,
                                opens: if jobs {
                                    super::features::AlertTarget::Jobs
                                } else {
                                    super::features::AlertTarget::Session(session)
                                },
                                settled: None,
                                sound: self.settings.alert_sound,
                            }],
                            self.extras.alert_clicks.clone(),
                            cx,
                        );
                    }
                }
                Effect::OfferCommand(request) => {
                    let what = if request.label.is_empty() {
                        "The hub asks to run a command in a terminal".to_owned()
                    } else {
                        format!("The hub asks to run “{}” in a terminal", request.label)
                    };
                    let preview = request.preview();
                    self.ui_bus.notice = match (preview.is_empty(), request.cwd.is_empty()) {
                        (true, true) => "The hub asks to open a terminal.".into(),
                        (true, false) => {
                            format!("The hub asks to open a terminal in {}.", request.cwd)
                        }
                        (false, true) => format!("{what}: {preview}"),
                        (false, false) => format!("{what} in {}: {preview}", request.cwd),
                    };
                    self.ui_bus.offer = Some(Offer::Command(request));
                }
                Effect::OfferPage(url) => {
                    self.ui_bus.notice = format!("The hub asks to show a web page: {url}");
                    self.ui_bus.offer = Some(Offer::Page(url));
                }
                Effect::Usage => self.open_usage(cx),
                Effect::FocusAgent(id) => {
                    if self.view.sessions.roster.iter().any(|s| s.id == id) {
                        self.project_filter = None;
                        self.triage.mark = None;
                        self.show_screen(Screen::Conversation, window, cx);
                        self.go_to_session(id.into(), window, cx);
                    } else {
                        // The full ID stays in the copyable request payload.
                        self.ui_bus.notice = format!(
                            "Requested session {} is unavailable on this hub.",
                            wks_native::conversation::presentation::head(&id, 8)
                        );
                    }
                }
                Effect::Conversation => self.show_screen(Screen::Conversation, window, cx),
                Effect::Settings => self.show_screen(Screen::Settings, window, cx),
                Effect::Recent => self.open_feature(Screen::Recent, window, cx),
                Effect::Inspector => {
                    if self.side_in_use() {
                        self.with_chat_in_use(window, cx, |chat, window, cx| {
                            chat.open_feature(Screen::Session, window, cx)
                        });
                    } else if self.selected_session().is_some() {
                        self.open_feature(Screen::Session, window, cx);
                    } else {
                        self.ui_bus.notice = "Select a session before opening its details.".into();
                    }
                }
                Effect::Changes(cwd) if cwd.is_empty() && self.side_in_use() => {
                    self.with_chat_in_use(window, cx, |chat, window, cx| {
                        chat.open_feature(Screen::Changes, window, cx)
                    });
                }
                Effect::Changes(cwd) => {
                    // The selected session's folder is on its own machine. One
                    // asked for by path is always here.
                    let (cwd, path) = if cwd.is_empty() {
                        self.selected_session()
                            .map(|s| (s.folder(), s.cwd.to_string()))
                            .unwrap_or_default()
                    } else {
                        (cwd.clone(), cwd)
                    };
                    if !wks_native::launch::absolute_directory(&path) {
                        self.ui_bus.notice =
                            "Changes requires an absolute project directory on the connected hub."
                                .into();
                        continue;
                    }
                    self.show_screen(Screen::Changes, window, cx);
                    self.open_review(&cwd, cx);
                }
                Effect::Spawn { cwd, claude } => {
                    if self.demo {
                        self.ui_bus.notice =
                            "Session creation is unavailable in the fixture workspace.".into();
                        continue;
                    }
                    self.show_new_session(window, cx);
                    if claude {
                        self.choose_provider(wks_native::kernel::Provider::Claude, window, cx);
                    }
                    if !cwd.is_empty() {
                        self.seed_project(&cwd, cx);
                        if !self.projects.picker_open {
                            self.prompt.update(cx, |input, cx| input.focus(window, cx));
                        }
                        self.load_models(false, cx);
                    }
                }
                Effect::Terminal { toggle } => {
                    self.with_chat_in_use(window, cx, |chat, window, cx| {
                        // Asked for by an agent, maybe: no shell is started on
                        // another machine for it.
                        if !chat.terminal.open && chat.refuse_offered_terminal(cx) {
                            return;
                        }
                        if toggle || !chat.terminal.open {
                            chat.toggle_terminal(window, cx);
                        }
                    });
                }
                Effect::PreviousAgent => self.move_selection(-1, cx),
                Effect::NextAgent => self.move_selection(1, cx),
                Effect::NextAttention => {
                    if !self.select_next_waiting(window, cx) {
                        self.ui_bus.notice = NOBODY_WAITING.into();
                    }
                }
            }
            if self.ui_bus.notice.is_empty() {
                (
                    self.ui_bus.notice,
                    self.ui_bus.payload,
                    self.ui_bus.guide,
                    self.ui_bus.offer,
                ) = previous;
            }
        }
    }

    /// The person accepted an offered command: run it in the terminal of the
    /// session it was requested for (else the selected one).
    fn accept_command(
        &mut self,
        request: TerminalRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ui_bus.offer = None;
        self.ui_bus.payload = None;
        let known = |id: &str| self.view.sessions.roster.iter().any(|s| s.id == id);
        let target = if known(&request.parent_session_id) {
            Some(request.parent_session_id.as_str().into())
        } else {
            self.session_on_screen()
                .filter(|id| known(id))
                .map(SessionId::from)
        };
        let Some(target) = target else {
            self.ui_bus.notice =
                "Select a session first: the command runs in that session’s terminal.".into();
            cx.notify();
            return;
        };
        if self
            .requested_session
            .as_ref()
            .is_some_and(|pinned| *pinned != target)
        {
            self.ui_bus.notice =
                "This window is pinned to another session; the command was not run.".into();
            cx.notify();
            return;
        }
        self.ui_bus.notice.clear();
        if self.in_open_split(target.as_str()) || !self.view.is_selected(target.as_str()) {
            self.project_filter = None;
            self.triage.mark = None;
            self.go_to_session(target.clone(), window, cx);
        }
        self.ui_bus.pending_run = Some((target.to_string(), request));
        self.run_pending_command(window, cx);
        cx.notify();
    }

    /// Type an accepted command once its session is the one on screen, so
    /// the terminal that opens is the one the command goes to.
    pub(in crate::ui) fn run_pending_command(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((target, _)) = &self.ui_bus.pending_run else {
            return;
        };
        if !self.view.sessions.roster.iter().any(|s| s.id == *target) {
            self.ui_bus.pending_run = None;
            self.ui_bus.notice = "The session the command was for is gone; nothing was run.".into();
            return;
        }
        let own = self.chat_in_window(target).cloned();
        let side = own.clone().or_else(|| self.side_showing(target).cloned());
        let shown = match &side {
            Some(chat) => chat.read(cx).selected_session().is_some(),
            None => self.view.is_selected(target),
        };
        if !shown {
            return;
        }
        let Some((target, request)) = self.ui_bus.pending_run.take() else {
            return;
        };
        let held = match side {
            Some(_) if own.is_some() => {
                let session = target.clone();
                self.in_chat_window(&session, cx, |chat, window, cx| {
                    chat.run_in_terminal(target, request, window, cx)
                })
                .flatten()
            }
            Some(chat) => chat.update(cx, |chat, cx| {
                chat.run_in_terminal(target, request, window, cx)
            }),
            None => self.run_in_terminal(target, request, window, cx),
        };
        if let Some(held) = held {
            self.ui_bus.notice = format!("The command was typed, not run. {held}");
        }
    }

    /// An agent here may ask for a terminal: it gets none on another machine.
    fn refuse_offered_terminal(&mut self, cx: &mut Context<Self>) -> bool {
        let remote = self.selected_remote();
        if remote {
            self.extras.notice = "An agent cannot open a terminal on another machine. Open it yourself to run something there.".into();
            cx.notify();
        }
        remote
    }

    /// Type `request` in the terminal of this chat's session, which is
    /// `target`. Why it was not run, when it was only typed.
    fn run_in_terminal(
        &mut self,
        target: String,
        request: TerminalRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<&'static str> {
        if self.refuse_offered_terminal(cx) {
            return None;
        }
        let cwd = self
            .selected_session()
            .map(|s| s.cwd.clone())
            .unwrap_or_default();
        self.show_screen(Screen::Conversation, window, cx);
        self.show_terminal(window, cx);
        let input = request.input(cwd.as_str());
        if !input.bytes.is_empty() {
            self.command(
                Command::Terminal(wks_native::sessions::terminal::Command::Input {
                    agent: target,
                    bytes: input.bytes,
                }),
                cx,
            );
        }
        input.held
    }
    /// A hub navigation request the window could not apply: a quiet card in
    /// the sidebar with its tone icon, the request copy action and dismiss.
    pub(in crate::ui) fn render_ui_notice(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let payload = self.ui_bus.payload.clone();
        let tone = match chrome::notice_tone(&self.ui_bus.notice) {
            // Requests that could not be applied are not app failures.
            chrome::Tone::Error | chrome::Tone::Success => chrome::Tone::Warning,
            tone => tone,
        };
        div().px_3().pb_3().child(
            chrome::card(p)
                .debug_selector(|| "sidebar-ui-notice".into())
                .rounded(px(p.control_radius))
                .pl_3()
                .pr_1()
                .py_1()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .pt_2()
                                .text_color(rgb(p.text))
                                .child(chrome::notice_line(self.ui_bus.notice.clone(), tone, p)),
                        )
                        .child(
                            self.icon_button("dismiss-ui-request", "Dismiss", IconName::Close, true)
                                .debug_selector(|| "dismiss-ui-request".into())
                                .size(px(24.))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ui_bus.notice.clear();
                                    this.ui_bus.payload = None;
                                    this.ui_bus.offer = None;
                                    cx.notify();
                                })),
                        ),
                )
                .when(payload.is_some() || self.ui_bus.guide || self.ui_bus.offer.is_some(), |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            // Align the quiet buttons' text with the message
                            // past the tone icon.
                            .ml(px(13.))
                            .when_some(self.ui_bus.offer.clone(), |d, offer| match offer {
                                Offer::Command(request) => d.child(
                                    self.quiet_button(
                                        "run-ui-request",
                                        if request.command.trim().is_empty() {
                                            "Open terminal"
                                        } else {
                                            "Run in terminal"
                                        },
                                        IconName::SquareTerminal,
                                        self.view.shell.connected,
                                    )
                                    .debug_selector(|| "run-ui-request".into())
                                    .py_1()
                                    .when(self.view.shell.connected, |d| {
                                        d.on_click(cx.listener(move |this, _, window, cx| {
                                            this.accept_command(request.clone(), window, cx)
                                        }))
                                    }),
                                ),
                                Offer::Jobs => d.child(
                                    self.quiet_button(
                                        "open-ui-jobs",
                                        "Open Jobs",
                                        IconName::Calendar,
                                        true,
                                    )
                                    .debug_selector(|| "open-ui-jobs".into())
                                    .py_1()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.ui_bus.notice.clear();
                                        this.ui_bus.offer = None;
                                        this.ui_bus.payload = None;
                                        this.open_feature(Screen::Jobs, window, cx)
                                    })),
                                ),
                                Offer::Page(url) => d
                                    .when(self.view.may_call(wks_native::kernel::methods::BROWSER_NAVIGATE), |d| {
                                        let url = url.clone();
                                        d.child(
                                            self.quiet_button(
                                                "open-ui-page-here",
                                                "Open here",
                                                IconName::Globe,
                                                true,
                                            )
                                            .debug_selector(|| "open-ui-page-here".into())
                                            .py_1()
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.ui_bus.notice.clear();
                                                this.ui_bus.offer = None;
                                                this.ui_bus.payload = None;
                                                this.with_chat_in_use(window, cx, |chat, window, cx| {
                                                    chat.open_in_browser_pane(&url, window, cx)
                                                });
                                                cx.notify();
                                            })),
                                        )
                                    })
                                    .child(
                                    self.quiet_button(
                                        "open-ui-page",
                                        "Open in browser",
                                        IconName::ExternalLink,
                                        true,
                                    )
                                    .debug_selector(|| "open-ui-page".into())
                                    .py_1()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.open_url(&url);
                                        this.ui_bus.notice.clear();
                                        this.ui_bus.offer = None;
                                        this.ui_bus.payload = None;
                                        cx.notify();
                                    })),
                                ),
                            })
                            .when_some(payload, |d, payload| {
                                d.child(
                                    self.quiet_button(
                                        "copy-ui-request",
                                        "Copy request",
                                        IconName::Copy,
                                        true,
                                    )
                                    .debug_selector(|| "copy-ui-request".into())
                                    .py_1()
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            payload.clone(),
                                        ));
                                    })),
                                )
                            })
                            .when(self.ui_bus.guide, |d| {
                                d.child(
                                    self.quiet_button(
                                        "native-guide",
                                        "Read native guide",
                                        IconName::BookOpen,
                                        true,
                                    )
                                    .py_1()
                                    .on_click(|_, _, cx| {
                                        cx.open_url("https://github.com/DJTouchette/workspacer/blob/main/apps/native/README.md")
                                    }),
                                )
                            }),
                    )
                }),
        )
    }
}

/// Jump to next waiting, when no session is.
pub(in crate::ui) const NOBODY_WAITING: &str = "No visible session needs you.";

impl Workspace {
    /// Ctrl/Cmd+J: the next session that needs you, after the open one.
    pub(in crate::ui) fn next_waiting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.select_next_waiting(window, cx) {
            // Its card is answered from the keyboard, so the composer does
            // not take the focus.
            self.with_chat_in_use(window, cx, |chat, window, _| window.focus(&chat.focus));
        } else {
            self.extras.notice = NOBODY_WAITING.into();
        }
        cx.notify();
    }

    /// Open the next waiting session in the sidebar's order; `false` when
    /// none is.
    fn select_next_waiting(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.next_needing_you(cx) else {
            return false;
        };
        // It may be one the picked count leaves out.
        let roster = &self.view.sessions.roster;
        if roster.iter().any(|s| s.id == id && self.unmarked(s)) {
            self.triage.mark = None;
        }
        self.show_screen(Screen::Conversation, window, cx);
        self.go_to_session(id.clone(), window, cx);
        // Once it is the open one: a closed Later or Done lists that.
        self.reveal_listed(id.as_str(), cx);
        true
    }

    /// The next listed session, after the open one, that Needs you counts: it
    /// asks something, failed or was cut off, or finished unread. One set
    /// aside or done is passed over unless it asks something, and one on a
    /// machine that cannot be reached always.
    pub(in crate::ui) fn next_needing_you(&self, cx: &App) -> Option<SessionId> {
        // The Lookout's own Session is behind its row:
        // its questions come first.
        let mut rows: Vec<_> = self
            .lookout_needing_answer(cx)
            .into_iter()
            .map(|s| (s, true))
            .collect();
        // Whichever count is picked: "working" hides just these.
        for listed in self.sections_marked(None, cx) {
            let section = listed.section;
            rows.extend(listed.rows.into_iter().map(|row| {
                let ix = row.index;
                let session = &self.view.sessions.roster[ix];
                // Later and Done are what `collapsible` names.
                let unseen = !section.collapsible() && self.sidebar_unseen(ix);
                (
                    session,
                    !self.unreachable(session)
                        && wks_native::kernel::sidebar::list::needs_you(session, unseen),
                )
            }));
        }
        // On from the window it last brought forward, if it did.
        let raised = self.split.last_raised.as_deref();
        let from = raised.or(self.session_on_screen());
        let start = rows
            .iter()
            .position(|(s, _)| Some(s.id.as_str()) == from)
            .map(|n| n + 1)
            .unwrap_or(0);
        (0..rows.len())
            .map(|offset| rows[(start + offset) % rows.len()])
            .find(|(_, needs)| *needs)
            .map(|(s, _)| s.id.clone())
    }
}
