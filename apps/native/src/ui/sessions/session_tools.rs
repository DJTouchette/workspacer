//! History and session controls beyond chat: the collapsed "Thinking" block,
//! per-message Rewind files / Undo from here / Fork from here, and the
//! Session page's Context, MCP and Codex cards (compact, fork, goal, review,
//! Windows sandbox). Every control is shown only where the session's
//! provider, transport and the connection's access can carry it out.
use super::*;
use crate::ui::shell::features;
use crate::ui::workspace::pull_request;
use gpui::AnyElement;
use gpui_component::tooltip::Tooltip;
use wks_native::kernel::methods;
use wks_native::{
    conversation::transcript::Row,
    requests::LaunchRequest,
    requests::SessionsRequest,
    sessions::checkpoints::RestoreTarget,
    sessions::codex_extras::{GoalChange, ReviewTarget},
    sessions::session_controls::{GoBack, refusal, usable_uuid},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum MessageActionKind {
    Rewind,
    Undo,
    Fork,
}

/// The confirmation open under one of the user's messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct MessageAction {
    pub session: String,
    pub row: u64,
    pub uuid: String,
    pub kind: MessageActionKind,
    /// Rewind: the recorded turn that began here, whose restore this is.
    /// Without one, Claude's own rewind.
    pub turn: Option<u64>,
    /// Rewind: the real call has been sent (after its preview).
    pub applied: bool,
    /// When the latest rewind call was asked for, to say when it is late.
    pub asked_at: std::time::Instant,
}

/// A fork from one message on its way. The fork's conversation stops before
/// the message, so its text goes to the fork's composer to edit and send.
pub(in crate::ui) struct ForkOut {
    session: String,
    uuid: String,
    text: String,
    /// The last fork request made before this one.
    after: u64,
}

/// How long a rewind may go unanswered before the panel offers Retry (the
/// daemon itself gives up after 30 seconds).
pub(in crate::ui) const REWIND_WAIT: std::time::Duration = std::time::Duration::from_secs(35);

/// What Review changes reviews; the text field supplies the branch, commit
/// or instructions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) enum ReviewKind {
    #[default]
    Uncommitted,
    Branch,
    Commit,
    Custom,
}

impl ReviewKind {
    const ALL: [Self; 4] = [Self::Uncommitted, Self::Branch, Self::Commit, Self::Custom];
    fn label(self) -> &'static str {
        match self {
            Self::Uncommitted => "Uncommitted",
            Self::Branch => "Branch",
            Self::Commit => "Commit",
            Self::Custom => "Custom",
        }
    }
    fn placeholder(self) -> &'static str {
        match self {
            Self::Uncommitted => "",
            Self::Branch => "Base branch, such as main",
            Self::Commit => "Commit SHA",
            Self::Custom => "What should the review look at?",
        }
    }
    fn target(self, text: &str) -> ReviewTarget {
        match self {
            Self::Uncommitted => ReviewTarget::Uncommitted,
            Self::Branch => ReviewTarget::BaseBranch(text.to_owned()),
            Self::Commit => ReviewTarget::Commit {
                sha: text.to_owned(),
                title: None,
            },
            Self::Custom => ReviewTarget::Custom(text.to_owned()),
        }
    }
}

/// Inputs and choices the Session page's cards keep between frames.
pub(in crate::ui) struct ToolsUi {
    pub message_action: Option<MessageAction>,
    /// A fork from one message, until the hub answers it.
    pub fork_out: Option<ForkOut>,
    /// The card id the question picker was built for (captured when the
    /// question set appeared), sent with its answers.
    pub question_card: Option<wks_native::kernel::PendingRequestId>,
    /// The card id a "Deny with note" box was opened on.
    pub deny_card: Option<wks_native::kernel::PendingRequestId>,
    /// An MCP link to open once its Open answer is accepted:
    /// (question signature, URL).
    pub open_after: Option<(String, String)>,
    /// The question set whose link was opened (each card opens at most once).
    pub opened: Option<String>,
    /// Wakes the rewind panel when its call is late.
    pub rewind_timer: Option<Task<()>>,
    pub compact_note: Entity<InputState>,
    pub review_kind: ReviewKind,
    pub review_text: Entity<InputState>,
    pub goal_objective: Entity<InputState>,
    pub goal_budget: Entity<InputState>,
}

impl ToolsUi {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        Self {
            message_action: None,
            fork_out: None,
            question_card: None,
            deny_card: None,
            open_after: None,
            opened: None,
            rewind_timer: None,
            compact_note: cx.new(|cx| {
                InputState::new(window, cx).placeholder("Optional: what the summary should keep")
            }),
            review_kind: ReviewKind::default(),
            review_text: cx.new(|cx| InputState::new(window, cx)),
            goal_objective: cx
                .new(|cx| InputState::new(window, cx).placeholder("What should Codex achieve?")),
            goal_budget: cx
                .new(|cx| InputState::new(window, cx).placeholder("Token budget (optional)")),
        }
    }
}

fn panel(p: Palette) -> Div {
    div()
        .w_full()
        .mt_1()
        .p_3()
        .rounded(px(p.control_radius))
        .bg(rgb(p.surface))
        .border_1()
        .border_color(rgb(p.border))
        .flex()
        .flex_col()
        .gap_2()
        .text_size(px(scale::META))
}

impl Workspace {
    /// The model's reasoning: a quiet, collapsed line that opens into its
    /// text. While it streams the line pulses beside the spinner and follows
    /// the newest line of thought; once something follows it, it reads
    /// "Thought for 12s" with the block's opening line as its title.
    pub(in crate::ui) fn render_thinking(
        &self,
        row: &Row,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let open_key = format!("{key}-thinking");
        let open = self.chat.open.get(&open_key).copied().unwrap_or(false);
        let rows = &self.view.conversation.transcript.rows;
        let at = rows
            .binary_search_by_key(&row.key, |r| r.key)
            .ok()
            .filter(|ix| rows[*ix].key == row.key);
        let next = at.and_then(|ix| rows.get(ix + 1));
        let working =
            self.view.shell.connected && self.selected_session().is_some_and(|s| s.working());
        let live = working && next.is_none();
        let label = if live {
            "Thinking".to_owned()
        } else {
            next.and_then(|n| Some(n.timestamp_ms? - row.timestamp_ms?))
                .filter(|ms| (1_000..3_600_000).contains(ms))
                .map(|ms| format!("Thought for {}", timing::duration_label(ms)))
                .unwrap_or_else(|| "Thought".into())
        };
        let mut lines = row
            .text
            .lines()
            .map(thinking_line)
            .filter(|l| !l.is_empty());
        let preview = if live {
            lines.next_back()
        } else {
            lines.next()
        }
        .unwrap_or_default();
        let toggle_key = open_key.clone();
        let title = div().flex_shrink_0().child(label);
        div()
            .debug_selector(|| "thinking-row".into())
            .w_full()
            .py_1()
            .flex()
            .flex_col()
            .text_size(px(scale::META))
            .text_color(rgb(p.muted))
            .child(
                div()
                    .id(SharedString::from(format!("{open_key}-toggle")))
                    .debug_selector(|| "thinking-toggle".into())
                    .flex()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .cursor_pointer()
                    .hover(move |s| s.text_color(rgb(p.text)))
                    .child(if live {
                        // A slow breath, so the line reads as alive without
                        // pulling the eye from the reply.
                        let t = gpui::bounce(gpui::ease_in_out)(motion::looping(
                            std::time::Duration::from_millis(1800),
                            0.5,
                        ));
                        title
                            .font_weight(FontWeight::MEDIUM)
                            .opacity(0.55 + 0.45 * t)
                            .into_any_element()
                    } else {
                        title.into_any_element()
                    })
                    // After the words, so they line up with the replies.
                    .child(if live && !open {
                        brand_spinner(10., p)
                    } else {
                        div().flex_shrink_0().child(
                            Icon::new(if open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .size(px(icon_size::XS)),
                        )
                    })
                    .when(!open && !preview.is_empty(), |d| {
                        d.child(
                            div()
                                .debug_selector(|| "thinking-preview".into())
                                .min_w_0()
                                .truncate()
                                .text_color(rgb(p.disabled))
                                .child(preview),
                        )
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_open(toggle_key.clone(), false, cx)
                    })),
            )
            .when(open, |d| {
                d.child(
                    div()
                        .debug_selector(|| "thinking-body".into())
                        .mt_1()
                        .pl_3()
                        .py_0p5()
                        .border_l_1()
                        .border_color(rgb(p.border))
                        // Reasoning is Markdown (bold step titles, lists,
                        // code); render it as the reply would, but muted.
                        .child(
                            self.render_markdown(
                                &format!("{key}-thinking-text"),
                                &row.text,
                                window,
                                cx,
                            )
                            .text_color(rgb(p.muted))
                            .line_height(gpui::relative(1.55)),
                        ),
                )
            })
    }

    /// Hover actions on one of the user's live messages. Only a message the
    /// provider can name (its `uuid`) offers them; steered messages never do.
    pub(in crate::ui) fn message_actions(
        &self,
        row: &Row,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(session) = self.selected_session() else {
            return Vec::new();
        };
        // A linked machine's assistant is only read here.
        if !usable_uuid(&row.uuid) || !self.view.shell.connected || session.read_only_here() {
            return Vec::new();
        }
        let mut actions = Vec::new();
        let mut push = |kind: MessageActionKind,
                        label: &'static str,
                        icon: IconName,
                        selector: &'static str| {
            let uuid = row.uuid.clone();
            let key = row.key;
            actions.push(
                self.message_icon_button(
                    SharedString::from(format!("{selector}-{}", row.key)),
                    label,
                    icon,
                )
                .debug_selector(move || selector.into())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_message_action(key, uuid.clone(), kind, cx)
                }))
                .into_any_element(),
            );
        };
        if !session.stopped()
            && let Some(go) = GoBack::of(&session.provider, &session.transport)
            && self.view.may_call(go.method())
        {
            match go {
                GoBack::RewindFiles => push(
                    MessageActionKind::Rewind,
                    go.label(),
                    IconName::Undo,
                    "rewind-files",
                ),
                GoBack::Revert => push(
                    MessageActionKind::Undo,
                    go.label(),
                    IconName::Undo,
                    "undo-from-here",
                ),
            }
        }
        // Codex finds a message's fork point through its live driver, so a
        // stopped Codex session forks only as a whole (Session details).
        if matches!(session.provider, Provider::Claude | Provider::Codex)
            && !(session.provider == Provider::Codex && session.stopped())
            && self.view.may_call(methods::LAUNCH_FORK)
        {
            push(
                MessageActionKind::Fork,
                "Fork from here",
                IconName::Plus,
                "fork-from-here",
            );
        }
        actions
    }

    pub(in crate::ui) fn open_message_action(
        &mut self,
        row: u64,
        uuid: String,
        kind: MessageActionKind,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.view.sessions.selected.clone() else {
            return;
        };
        let turn = (kind == MessageActionKind::Rewind)
            .then(|| self.turn_of_message(row))
            .flatten();
        self.tools.message_action = Some(MessageAction {
            session: session.to_string(),
            row,
            uuid,
            kind,
            turn,
            applied: false,
            asked_at: std::time::Instant::now(),
        });
        if let Some(turn) = turn {
            // The engine's snapshots hold every file, the user's own edits
            // and what a shell command wrote included, and can be undone.
            self.turn_changes.open = None;
            self.ask_restore(RestoreTarget::Turn(turn), true, None, cx);
        } else if kind == MessageActionKind::Rewind {
            // The preview first: nothing changes until the user has seen what
            // would be restored. It supersedes any other preview in flight.
            self.ask_rewind(false, cx);
        }
        self.remeasure_rows(cx);
    }

    /// Send the open panel's rewind call (the preview, or the real one) and
    /// wake the panel if it goes unanswered.
    fn ask_rewind(&mut self, apply: bool, cx: &mut Context<Self>) {
        let Some(action) = self.tools.message_action.as_mut() else {
            return;
        };
        action.applied = apply;
        action.asked_at = std::time::Instant::now();
        let request = SessionsRequest::RewindFiles {
            session: action.session.clone(),
            message: action.uuid.clone(),
            preview: !apply,
        };
        self.request(request, cx);
        self.tools.rewind_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(REWIND_WAIT + std::time::Duration::from_millis(100))
                .await;
            let _ = this.update(cx, |this, cx| this.remeasure_rows(cx));
        }));
        self.remeasure_rows(cx);
    }

    fn close_message_action(&mut self, cx: &mut Context<Self>) {
        self.tools.message_action = None;
        self.tools.rewind_timer = None;
        self.remeasure_rows(cx);
    }

    /// The transcript caches row heights; a panel that opens, closes or
    /// changes inside a row must have them measured again.
    fn remeasure_rows(&mut self, cx: &mut Context<Self>) {
        let anchor = self.scroll_anchor();
        let count = self.view.conversation.transcript.rows.len();
        self.list.splice(0..count, count);
        self.list.scroll_to(anchor);
        cx.notify();
    }

    /// Before a new view lands: a panel for another session, or for a message
    /// that has gone, closes; a rewind answer re-measures its row.
    pub(in crate::ui) fn sync_message_action(&mut self, next: &View, cx: &mut Context<Self>) {
        let Some(action) = &self.tools.message_action else {
            return;
        };
        let gone = !next.is_selected(&action.session)
            || next.sessions.child.is_some()
            || !next
                .conversation
                .transcript
                .rows
                .iter()
                .any(|r| r.key == action.row && r.uuid == action.uuid);
        if gone {
            self.tools.message_action = None;
            return;
        }
        let state = |view: &View| view.sessions.rewind.status().map(|s| (s.number, s.loading));
        if state(&self.view) != state(next) {
            let count = next
                .conversation
                .transcript
                .rows
                .len()
                .max(self.view.conversation.transcript.rows.len());
            let anchor = self.scroll_anchor();
            self.list
                .splice(0..self.view.conversation.transcript.rows.len(), count);
            self.list.scroll_to(anchor);
            cx.notify();
        }
    }

    /// Before a new view lands: what became of the fork from a message.
    pub(in crate::ui) fn sync_message_fork(
        &mut self,
        next: &View,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(out) = &self.tools.fork_out else {
            return;
        };
        let slot = &next.launch.fork;
        let Some(state) = slot
            .status()
            .filter(|state| state.number > out.after && !state.loading)
        else {
            return;
        };
        let ours = matches!(state.request, LaunchRequest::Fork { session, at: Some(at), .. }
            if *session == out.session && *at == out.uuid);
        let error = state.error.map(str::to_owned);
        let Some(out) = self.tools.fork_out.take().filter(|_| ours) else {
            return;
        };
        match error {
            Some(error) => {
                self.extras.notice = format!("Could not fork: {}", refusal(&error));
                cx.notify();
            }
            None => {
                if let Some(forked) = slot.value.as_deref() {
                    let session = forked.session.to_string();
                    self.set_draft_of(&session, out.text, window, cx);
                }
            }
        }
    }

    /// The confirmation under a message, while one is open for it.
    pub(in crate::ui) fn render_message_action(
        &self,
        row: &Row,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let action = self.tools.message_action.as_ref()?;
        if action.row != row.key || !self.view.is_selected(&action.session) {
            return None;
        }
        let p = self.palette();
        let enabled = self.view.shell.connected && !self.view.shell.busy;
        let cancel = |label: &'static str| {
            self.button("message-action-cancel", label, true)
                .debug_selector(|| "message-action-cancel".into())
                .on_click(cx.listener(|this, _, _, cx| this.close_message_action(cx)))
        };
        let card = panel(p).debug_selector(|| "message-action-panel".into());
        if let Some(turn) = action.turn {
            return Some(card.child(self.render_turn_restore(&action.session, turn, cx)));
        }
        Some(match action.kind {
            MessageActionKind::Rewind => {
                let rewind = &self.view.sessions.rewind;
                let state = rewind.status().filter(|s| {
                    matches!(s.request, SessionsRequest::RewindFiles { session, message, preview }
                        if *session == action.session && *message == action.uuid
                            && *preview != action.applied)
                });
                let answer = rewind.value.as_deref().cloned().unwrap_or_default();
                let line = |text: String, tone: chrome::Tone| {
                    chrome::notice_line(text, tone, p)
                        .debug_selector(|| "message-action-status".into())
                };
                // Retry asks for a fresh preview: it changes nothing, so it is
                // always safe, even after a real rewind's outcome went unknown.
                let retry = || {
                    self.button("rewind-retry", "Retry", enabled)
                        .debug_selector(|| "rewind-retry".into())
                        .when(enabled, |d| {
                            d.on_click(cx.listener(|this, _, _, cx| this.ask_rewind(false, cx)))
                        })
                };
                let late = action.asked_at.elapsed() >= REWIND_WAIT;
                let other_real = rewind.status().is_some_and(|s| {
                    s.loading
                        && matches!(
                            s.request,
                            SessionsRequest::RewindFiles { preview: false, .. }
                        )
                });
                let buttons = |retry_too: bool, close: &'static str| {
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(cancel(close))
                        .when(retry_too, |d| d.child(retry()))
                };
                match state {
                    None if other_real => card
                        .child(line(
                            "Another rewind is still finishing; try again when it has.".into(),
                            chrome::Tone::Warning,
                        ))
                        .child(buttons(true, "Cancel")),
                    None | Some(_)
                        if late && state.is_none_or(|s| s.loading) && !action.applied =>
                    {
                        card.child(line(
                            "No answer from Claude yet. It may still be busy; try again.".into(),
                            chrome::Tone::Error,
                        ))
                        .child(buttons(true, "Cancel"))
                    }
                    None => card
                        .child(line(
                            "Checking what would change…".into(),
                            chrome::Tone::Loading,
                        ))
                        .child(buttons(false, "Cancel")),
                    Some(s) if s.loading => card
                        .child(line(
                            if action.applied {
                                "Rewinding files…".into()
                            } else {
                                "Checking what would change…".into()
                            },
                            chrome::Tone::Loading,
                        ))
                        .child(buttons(
                            false,
                            if action.applied { "Close" } else { "Cancel" },
                        )),
                    Some(s) if s.error.is_some() => card
                        .child(line(
                            refusal(s.error.unwrap_or_default()),
                            chrome::Tone::Error,
                        ))
                        .child(buttons(true, "Close")),
                    Some(_) if action.applied => {
                        let result = answer;
                        let (text, tone) = match result.error {
                            Some(error) => (error, chrome::Tone::Error),
                            None => (
                                "Claude put back the files it edited with its own tools since this message. What shell commands changed is still there."
                                    .to_owned(),
                                chrome::Tone::Success,
                            ),
                        };
                        card.child(line(text, tone))
                            .child(div().flex().justify_end().child(cancel("Close")))
                    }
                    Some(_) => {
                        let preview = answer;
                        let can = preview.can_rewind && preview.error.is_none();
                        let more = preview.files.len().saturating_sub(8);
                        card.child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.text))
                                .child("Rewind files to this message?"),
                        )
                        .child(line(
                            preview.summary(),
                            if can {
                                chrome::Tone::Info
                            } else {
                                chrome::Tone::Error
                            },
                        ))
                        .children(preview.files.iter().take(8).map(|file| {
                            div()
                                .pl(px(19.))
                                .truncate()
                                .font_family(mono_font())
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child(file.clone())
                        }))
                        .when(more > 0, |d| {
                            d.child(
                                div()
                                    .pl(px(19.))
                                    .text_color(rgb(p.muted))
                                    .child(format!("and {more} more")),
                            )
                        })
                        .when(can, |d| {
                            d.child(
                                chrome::notice_line(
                                    "Workspacer has no snapshot from this message, so this is Claude's own rewind. It drops every later edit to these files, yours included, and misses what shell commands changed. It cannot be undone.",
                                    chrome::Tone::Warning,
                                    p,
                                )
                                .debug_selector(|| "rewind-files-limits".into()),
                            )
                            .child(div().text_color(rgb(p.muted)).child(
                                "Only files are restored; the conversation stays as it is.",
                            ))
                        })
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .child(cancel("Cancel"))
                                .when(can, |d| {
                                    d.child(
                                        self.danger_button(
                                            "rewind-files-confirm",
                                            "Rewind files",
                                            enabled,
                                        )
                                        .debug_selector(|| "rewind-files-confirm".into())
                                        .when(
                                            enabled,
                                            |d| {
                                                d.on_click(cx.listener(|this, _, _, cx| {
                                                    this.confirm_rewind(cx)
                                                }))
                                            },
                                        ),
                                    )
                                }),
                        )
                    }
                }
            }
            MessageActionKind::Undo => {
                let uuid = action.uuid.clone();
                card.child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.text))
                        .child("Undo from this message?"),
                )
                .child(div().text_color(rgb(p.muted)).child(
                    format!(
                        "Codex drops this message and every turn after it; the conversation goes back to just before it. Files the agent changed are not restored{}",
                        if self.turn_of_message(row.key).is_some() {
                            "; to put them back too, use Restore files on the turn's changes card first."
                        } else {
                            "."
                        }
                    ),
                ))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(cancel("Cancel"))
                        .child(
                            self.danger_button("undo-confirm", "Undo from here", enabled)
                                .debug_selector(|| "undo-confirm".into())
                                .when(enabled, |d| {
                                    d.on_click(cx.listener(move |this, _, _, cx| {
                                        this.act(Action::Revert(uuid.clone()), cx);
                                        this.close_message_action(cx);
                                    }))
                                }),
                        ),
                )
            }
            MessageActionKind::Fork => {
                let (session, uuid) = (action.session.clone(), action.uuid.clone());
                let forking = self.view.loading("fork");
                // A shortened row does not hold the whole message to resend.
                let text = if row.truncated {
                    String::new()
                } else {
                    row.text.clone()
                };
                card.child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.text))
                        .child("Fork from this message?"),
                )
                .child(div().text_color(rgb(p.muted)).child(
                    "A new session starts with the conversation before this message, and the message waits in its composer. This one keeps running unchanged.",
                ))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(cancel("Cancel"))
                        .child(
                            self.primary_button("fork-confirm", "Fork", enabled && !forking)
                                .debug_selector(|| "fork-confirm".into())
                                .when(enabled && !forking, |d| {
                                    d.on_click(cx.listener(move |this, _, _, cx| {
                                        let last = this.view.launch.fork.status();
                                        this.tools.fork_out = Some(ForkOut {
                                            session: session.clone(),
                                            uuid: uuid.clone(),
                                            text: text.clone(),
                                            after: last.map_or(0, |state| state.number),
                                        });
                                        this.request(
                                            LaunchRequest::Fork {
                                                session: session.clone(),
                                                at: Some(uuid.clone()),
                                                label: None,
                                            },
                                            cx,
                                        );
                                        this.close_message_action(cx);
                                    }))
                                }),
                        ),
                )
            }
        })
    }

    fn confirm_rewind(&mut self, cx: &mut Context<Self>) {
        self.ask_rewind(true, cx);
    }

    /// Session page: compaction and forking for a managed session.
    pub(in crate::ui) fn render_context_card(
        &self,
        s: &Session,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let p = self.palette();
        let compact = s.provider.launchable() && self.view.may_call(methods::SESSIONS_COMPACT);
        let fork = matches!(s.provider, Provider::Claude | Provider::Codex)
            && self.view.may_call(methods::LAUNCH_FORK);
        if !compact && !fork {
            return None;
        }
        let live = self.view.shell.connected && !s.stopped();
        let can_compact = live && !self.view.shell.busy && !s.compacting;
        let forking = self.view.launch.fork.status().filter(|state| {
            matches!(state.request, LaunchRequest::Fork { session, at: None, .. } if *session == s.id)
        });
        let history = match (s.compaction_count, s.last_compact_at) {
            (0, _) => None,
            (n, at) => Some(format!(
                "Compacted {n} time{}{}",
                if n == 1 { "" } else { "s" },
                at.map(|at| format!(
                    " · last {}",
                    timing::timestamp_label(
                        Some(at),
                        timing::now_ms(),
                        self.settings.twelve_hour_clock
                    )
                ))
                .unwrap_or_default()
            )),
        };
        Some(
            chrome::card(p)
                .debug_selector(|| "context-card".into())
                .px_4()
                .pt_4()
                .pb_1()
                .flex()
                .flex_col()
                .child(features::card_heading("Context and history", None, p).pb_1())
                .when(compact, |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .pt_2()
                            .pb_3()
                            .child(
                                features::action_row(
                                    "Compact context",
                                    if s.compacting {
                                        "Compacting the conversation now…".to_owned()
                                    } else if !live {
                                        history.clone().unwrap_or_else(|| {
                                            "Available while the agent is running.".into()
                                        })
                                    } else {
                                        history.clone().unwrap_or_else(|| {
                                            "Summarises the conversation so far to free context. The agent keeps working from the summary.".into()
                                        })
                                    },
                                    None,
                                    p,
                                )
                                .py_0()
                                .border_t_0(),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .child(Input::new(&self.tools.compact_note)),
                                    )
                                    .child(
                                        self.button("compact-context", "Compact", can_compact)
                                            .debug_selector(|| "compact-context".into())
                                            .flex_shrink_0()
                                            .py(px(6.))
                                            .when(can_compact, |d| {
                                                d.on_click(cx.listener(|this, _, window, cx| {
                                                    this.compact_context(window, cx)
                                                }))
                                            }),
                                    ),
                            ),
                    )
                })
                .when(fork, |d| {
                    let id = s.id.clone();
                    let busy = forking.is_some_and(|f| f.loading);
                    let enabled = self.view.shell.connected && !busy;
                    d.child(
                        features::action_row(
                            "Fork session",
                            match forking {
                                Some(f) if f.loading => "Forking…".to_owned(),
                                Some(f) if f.error.is_some() => {
                                    refusal(f.error.unwrap_or_default())
                                }
                                _ => "A new session with this conversation; this one keeps running."
                                    .to_owned(),
                            },
                            Some(
                                self.button("fork-session", "Fork", enabled)
                                    .debug_selector(|| "fork-session".into())
                                    .when(enabled, |d| {
                                        d.on_click(cx.listener(move |this, _, _, cx| {
                                            this.request(
                                                LaunchRequest::Fork {
                                                    session: id.to_string(),
                                                    at: None,
                                                    label: None,
                                                },
                                                cx,
                                            )
                                        }))
                                    })
                                    .into_any_element(),
                            ),
                            p,
                        )
                        .when(!compact, |d| d.border_t_0()),
                    )
                }),
        )
    }

    pub(in crate::ui) fn compact_context(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let note = self.tools.compact_note.read(cx).value().trim().to_owned();
        self.tools
            .compact_note
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.act(Action::Compact(note), cx);
    }

    /// Session page: MCP servers as the provider reports them, with
    /// Reconnect for a failed one.
    pub(in crate::ui) fn render_mcp_card(
        &self,
        s: &Session,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let servers = s.status.mcp_servers.as_ref()?;
        let p = self.palette();
        let live = self.view.shell.connected && !s.stopped() && !self.view.shell.busy;
        let reconnect = live && self.view.may_call(methods::SESSIONS_MCP_RECONNECT);
        let refresh = live && self.view.may_call(methods::SESSIONS_MCP_STATUS);
        let failed = servers.iter().filter(|m| m.failed()).count();
        let summary = match (servers.len(), failed) {
            (0, _) => Some("This session has no MCP servers.".to_owned()),
            (_, 0) => None,
            (n, f) => Some(format!("{f} of {n} failed to connect.")),
        };
        Some(
            chrome::card(p)
                .debug_selector(|| "mcp-card".into())
                .px_4()
                .pt_4()
                .pb_1()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap_2()
                        .pb_3()
                        .child(div().flex_1().min_w_0().child(features::card_heading(
                            "MCP servers",
                            None,
                            p,
                        )))
                        .child(
                            self.quiet_button("mcp-refresh", "Refresh", IconName::Redo, refresh)
                                .debug_selector(|| "mcp-refresh".into())
                                .my(px(-6.))
                                .when(refresh, |d| {
                                    d.on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.act(Action::McpStatus, cx)
                                        }),
                                    )
                                }),
                        ),
                )
                .when_some(summary, |d, summary| {
                    d.child(
                        div()
                            .pb_3()
                            .text_size(px(chrome::scale::META))
                            .text_color(rgb(p.muted))
                            .child(summary),
                    )
                })
                .when(s.provider == Provider::Codex && failed > 0, |d| {
                    d.child(
                        div()
                            .debug_selector(|| "mcp-codex-reload".into())
                            .pb_3()
                            .child(chrome::notice_line(
                                "Codex reconnects by reloading every MCP server of this session, not only the one you choose.",
                                chrome::Tone::Info,
                                p,
                            )),
                    )
                })
                .children(servers.iter().enumerate().map(|(ix, server)| {
                    let color = match server.status.as_str() {
                        "connected" => p.success,
                        "failed" => p.error,
                        "needs-auth" | "pending" => p.warning,
                        _ => p.muted,
                    };
                    let name = server.name.clone();
                    div()
                        .debug_selector(move || format!("mcp-server-{ix}"))
                        .min_h(px(40.))
                        .py_1()
                        .border_t_1()
                        .border_color(rgb(p.border))
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(chrome::scale::META))
                        .child(status_dot(color))
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(220.))
                                .truncate()
                                .text_size(px(chrome::scale::BODY))
                                .font_weight(FontWeight::MEDIUM)
                                .child(server.name.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(rgb(if server.failed() { p.error } else { p.muted }))
                                .child(match &server.error {
                                    Some(error) => format!("{} · {error}", server.status_label()),
                                    None => server.status_label().to_owned(),
                                }),
                        )
                        .when(server.failed(), |d| {
                            d.child(
                                self.button(
                                    SharedString::from(format!("mcp-reconnect-{ix}")),
                                    "Reconnect",
                                    reconnect,
                                )
                                .debug_selector(move || format!("mcp-reconnect-{ix}"))
                                .py(px(6.))
                                .when(reconnect, |d| {
                                    d.on_click(cx.listener(move |this, _, _, cx| {
                                        this.act(Action::McpReconnect(name.clone()), cx)
                                    }))
                                }),
                            )
                        })
                }))
                .when(s.provider.is_claude() && !self.demo, |d| {
                    d.child(
                        div()
                            .py_3()
                            .border_t_1()
                            .border_color(rgb(p.border))
                            .child(self.render_external_mcp(cx)),
                    )
                }),
        )
    }

    /// Session page, Codex: the thread's goal, a review of changes and the
    /// Windows sandbox.
    pub(in crate::ui) fn render_codex_card(
        &self,
        s: &Session,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if s.provider != Provider::Codex {
            return None;
        }
        let p = self.palette();
        let live = self.view.shell.connected && !s.stopped() && !self.view.shell.busy;
        let goals = self.view.may_call(methods::SESSIONS_SET_GOAL);
        let review = self.view.may_call(methods::SESSIONS_REVIEW);
        let sandbox = s
            .windows_sandbox
            .as_ref()
            .filter(|_| self.view.may_call(methods::SESSIONS_WINDOWS_SANDBOX_SETUP));
        if !goals && !review && sandbox.is_none() {
            return None;
        }
        // Each section after the first sits under a divider.
        let mut sections = 0;
        let mut section_frame = |selector: &'static str, title: &'static str| {
            sections += 1;
            div()
                .debug_selector(move || selector.into())
                .flex()
                .flex_col()
                .gap_2()
                .py_3()
                .when(sections > 1, |d| d.border_t_1().border_color(rgb(p.border)))
                .child(
                    div()
                        .text_size(px(chrome::scale::BODY))
                        .font_weight(FontWeight::MEDIUM)
                        .child(title),
                )
        };
        let card = chrome::card(p)
            .debug_selector(|| "codex-card".into())
            .px_4()
            .pt_4()
            .pb_1()
            .flex()
            .flex_col()
            .child(features::card_heading("Codex", None, p));
        let card = card.when(goals, |d| {
            let goal = s.goal.clone();
            let mut section = section_frame("goal-section", "Goal");
            if let Some(goal) = &goal {
                let status = goal.status.clone();
                let usage = goal.usage();
                section = section
                    .child(
                        div()
                            .debug_selector(|| "goal-current".into())
                            .text_size(px(chrome::scale::BODY))
                            .text_color(rgb(p.text))
                            .child(goal.objective.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(chrome::scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(if usage.is_empty() {
                                goal.status_label()
                            } else {
                                format!("{} · {usage}", goal.status_label())
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child({
                                let (label, next) = if status == "paused" {
                                    ("Resume goal", "active")
                                } else {
                                    ("Pause goal", "paused")
                                };
                                self.button("goal-pause", label, live)
                                    .debug_selector(|| "goal-pause".into())
                                    .when(live, |d| {
                                        d.on_click(cx.listener(move |this, _, _, cx| {
                                            this.act(
                                                Action::Goal(GoalChange::Status(next.into())),
                                                cx,
                                            )
                                        }))
                                    })
                            })
                            .when(status != "complete", |d| {
                                d.child(
                                    self.button("goal-complete", "Mark complete", live)
                                        .debug_selector(|| "goal-complete".into())
                                        .when(live, |d| {
                                            d.on_click(cx.listener(|this, _, _, cx| {
                                                this.act(
                                                    Action::Goal(GoalChange::Status(
                                                        "complete".into(),
                                                    )),
                                                    cx,
                                                )
                                            }))
                                        }),
                                )
                            })
                            .child(
                                self.danger_button("goal-clear", "Clear goal", live)
                                    .debug_selector(|| "goal-clear".into())
                                    .when(live, |d| {
                                        d.on_click(cx.listener(|this, _, _, cx| {
                                            this.act(Action::Goal(GoalChange::Clear), cx)
                                        }))
                                    }),
                            ),
                    );
            }
            section = section.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(180.))
                            .child(Input::new(&self.tools.goal_objective)),
                    )
                    .child(div().w(px(180.)).child(Input::new(&self.tools.goal_budget)))
                    .child(
                        self.button(
                            "goal-save",
                            if goal.is_some() {
                                "Update goal"
                            } else {
                                "Set goal"
                            },
                            live,
                        )
                        .debug_selector(|| "goal-save".into())
                        .when(live, |d| {
                            d.on_click(
                                cx.listener(|this, _, window, cx| this.save_goal(window, cx)),
                            )
                        }),
                    ),
            );
            d.child(section)
        });
        let card = card.when(review, |d| {
            let kind = self.tools.review_kind;
            d.child(
                section_frame("review-section", "Review changes")
                    .child(div().flex().child(self.segmented(
                        "review-kind",
                        ReviewKind::ALL
                            .into_iter()
                            .map(|choice| (choice, choice.label().to_owned()))
                            .collect(),
                        kind,
                        |this, choice, window, cx| {
                            this.tools.review_kind = choice;
                            let placeholder = choice.placeholder();
                            this.tools.review_text.update(cx, |input, cx| {
                                input.set_placeholder(placeholder, window, cx)
                            });
                            cx.notify();
                        },
                        cx,
                    )))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(kind != ReviewKind::Uncommitted, |d| {
                                d.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(Input::new(&self.tools.review_text)),
                                )
                            })
                            .when(kind == ReviewKind::Uncommitted, |d| {
                                d.child(
                                    div()
                                        .flex_1()
                                        .text_size(px(chrome::scale::CAPTION))
                                        .text_color(rgb(p.muted))
                                        .child("Codex reviews the working tree's uncommitted changes in this conversation."),
                                )
                            })
                            .child(
                                self.button("review-start", "Start review", live)
                                    .debug_selector(|| "review-start".into())
                                    .when(live, |d| {
                                        d.on_click(
                                            cx.listener(|this, _, _, cx| this.start_review(cx)),
                                        )
                                    }),
                            ),
                    ),
            )
        });
        let card = card.when_some(sandbox, |d, sandbox| {
            let setting_up = sandbox.setting_up();
            let enabled = live && !sandbox.ready && !setting_up;
            d.child(
                section_frame("sandbox-section", "Windows sandbox").child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div().flex_1().min_w_0().child(chrome::notice_line(
                                sandbox
                                    .notice()
                                    .unwrap_or_else(|| "Codex's Windows sandbox is ready.".into()),
                                if sandbox.ready {
                                    chrome::Tone::Success
                                } else if setting_up {
                                    chrome::Tone::Loading
                                } else {
                                    chrome::Tone::Warning
                                },
                                p,
                            )),
                        )
                        .when(!sandbox.ready, |d| {
                            d.child(
                                self.button("sandbox-setup", "Set up sandbox", enabled)
                                    .debug_selector(|| "sandbox-setup".into())
                                    .when(enabled, |d| {
                                        d.on_click(cx.listener(|this, _, _, cx| {
                                            this.act(Action::SandboxSetup, cx)
                                        }))
                                    }),
                            )
                        }),
                ),
            )
        });
        Some(card)
    }

    fn save_goal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let objective = self.tools.goal_objective.read(cx).value().trim().to_owned();
        let budget = self.tools.goal_budget.read(cx).value().to_string();
        if objective.is_empty() {
            self.extras.notice = "Describe the goal first.".into();
            cx.notify();
            return;
        }
        let token_budget = match wks_native::sessions::codex_extras::parse_budget(&budget) {
            Ok(budget) => budget,
            Err(why) => {
                self.extras.notice = why.into();
                cx.notify();
                return;
            }
        };
        for input in [&self.tools.goal_objective, &self.tools.goal_budget] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.act(
            Action::Goal(GoalChange::Set {
                objective,
                token_budget,
            }),
            cx,
        );
    }

    fn start_review(&mut self, cx: &mut Context<Self>) {
        let text = self.tools.review_text.read(cx).value().to_string();
        let target = self.tools.review_kind.target(&text);
        if let Err(why) = target.wire() {
            self.extras.notice = why.into();
            cx.notify();
            return;
        }
        self.act(Action::Review(target), cx);
    }

    /// Small status chips for the title capsule, each shown only when the
    /// session reports its fact: compacting, Codex plan mode, the goal, a
    /// running hook, failed MCP servers and fast mode.
    pub(in crate::ui) fn status_chips(
        &self,
        session: &Session,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let p = self.palette();
        let chip = |id: &'static str, text: String, color: u32| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .flex_shrink_0()
                .max_w(px(180.))
                .truncate()
                .px_2()
                .py(px(3.))
                .rounded_full()
                .bg(rgb(p.selected))
                .text_size(px(scale::CAPTION))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(color))
                .child(text)
        };
        let mut chips = Vec::new();
        if session.compacting {
            chips.push(
                chip("title-compacting", "Compacting…".into(), p.accent)
                    .tooltip(|window, cx| {
                        Tooltip::new("Summarising the conversation to free context")
                            .build(window, cx)
                    })
                    .into_any_element(),
            );
        }
        if let Some(resting) = session.resting_label(timing::now_ms()) {
            chips.push(
                chip("title-resting", resting, p.accent)
                    .tooltip(|window, cx| {
                        Tooltip::new(
                            "Persistent mode is waiting between checks and spends no tokens; \
                             new input wakes it",
                        )
                        .build(window, cx)
                    })
                    .into_any_element(),
            );
        }
        if narrow {
            return chips;
        }
        if session.persistent() {
            chips.push(
                chip("title-persistent", "∞ Persistent".into(), p.accent)
                    .tooltip(|window, cx| {
                        Tooltip::new(
                            "Codex keeps working toward the goal without waiting for another \
                             prompt; /persistent turns it off",
                        )
                        .build(window, cx)
                    })
                    .into_any_element(),
            );
        }
        if session.in_plan_mode() {
            chips.push(
                chip("title-plan", "Plan".into(), p.accent)
                    .tooltip(|window, cx| {
                        Tooltip::new("Codex plans before it acts in its next turns")
                            .build(window, cx)
                    })
                    .into_any_element(),
            );
        }
        if let Some(goal) = &session.goal {
            let tip = SharedString::from(format!("Goal: {}", goal.objective));
            chips.push(
                chip(
                    "title-goal",
                    format!("Goal · {}", goal.status_label()),
                    p.muted,
                )
                .cursor_pointer()
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_click(
                    cx.listener(|this, _, window, cx| {
                        this.open_feature(Screen::Session, window, cx)
                    }),
                )
                .into_any_element(),
            );
        }
        // Running hooks stay out of the title: most finish in a moment, so
        // a chip for each one only flickered the bar.
        if let Some(link) = &session.pull_request
            && !self.live_rail_shows(narrow)
        {
            let tip = SharedString::from(pull_request::chip_tip(link, p));
            let (text, color) = pull_request::chip_text(link, p);
            chips.push(
                chip("title-pr", text, color)
                    .cursor_pointer()
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_feature(Screen::PullRequest, window, cx)
                    }))
                    .into_any_element(),
            );
        }
        if let Some(text) = super::session_refs::chip_text(&session.references) {
            let tip = SharedString::from(super::session_refs::chip_tip(&session.references));
            chips.push(
                chip("title-refs", text, p.muted)
                    .cursor_pointer()
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_feature(Screen::Session, window, cx)
                    }))
                    .into_any_element(),
            );
        }
        let failed = session.status.failed_servers();
        if failed > 0 {
            chips.push(
                chip("title-mcp", format!("MCP · {failed} failed"), p.error)
                    .cursor_pointer()
                    .tooltip(|window, cx| {
                        Tooltip::new("Open Session details to reconnect").build(window, cx)
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_feature(Screen::Session, window, cx)
                    }))
                    .into_any_element(),
            );
        }
        if let Some(label) = session.status.fast_label() {
            let on = session.status.fast_mode.as_deref() != Some("off");
            let reason = session.status.fast_mode_disabled_reason.clone();
            let toggle = self.view.shell.connected
                && !session.stopped()
                && !self.view.shell.busy
                && self.view.may_call(methods::SESSIONS_SET_FAST_MODE)
                && (on || reason.is_none());
            let tip = SharedString::from(match &reason {
                Some(reason) => format!("Fast mode unavailable: {reason}"),
                None if on => "Fast mode is on. Click to turn it off".into(),
                None => "Fast mode is off. Click to turn it on".into(),
            });
            chips.push(
                chip(
                    "title-fast",
                    label.into(),
                    if on { p.accent } else { p.muted },
                )
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .when(toggle, |d| {
                    d.cursor_pointer().on_click(
                        cx.listener(move |this, _, _, cx| this.act(Action::SetFastMode(!on), cx)),
                    )
                })
                .into_any_element(),
            );
        }
        chips
    }
}

/// One line of reasoning as a one-line preview: summaries often head each
/// step with a bold or `#` title, which reads as noise when shown inline.
fn thinking_line(line: &str) -> String {
    let line = line.trim().trim_start_matches('#').trim();
    let line = line
        .strip_prefix("**")
        .and_then(|l| l.strip_suffix("**"))
        .unwrap_or(line);
    line.trim().to_owned()
}

#[cfg(test)]
mod thinking_tests {
    use super::thinking_line;

    #[test]
    fn previews_drop_heading_marks() {
        assert_eq!(
            thinking_line("  **Planning the fix**  "),
            "Planning the fix"
        );
        assert_eq!(thinking_line("## Reading the lexer"), "Reading the lexer");
        assert_eq!(
            thinking_line("Look at **this** first"),
            "Look at **this** first"
        );
    }
}
