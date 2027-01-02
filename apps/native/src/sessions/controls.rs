//! Live controls on one session ([`Action`]): what each sends on the wire
//! and how a card's decision binds to the pending request the user saw.
use serde_json::{Value, json};

use crate::kernel::{PendingRequestId, SessionId, methods};

/// The most characters a denial's note may have; the engine keeps no more.
pub const MAX_NOTE: usize = 4000;

#[derive(Clone, Debug)]
pub enum Action {
    /// `sessions.sendMessage` with the hub's default delivery: while a turn
    /// runs the agent reads it at its next step (Claude's tool boundary,
    /// Codex's `turn/steer`); otherwise it starts a turn.
    Send(String),
    /// `delivery: "now"`: the agent sets background work aside (Claude) or
    /// is interrupted (Codex) and reads the message immediately.
    SendNow(String),
    /// [`Self::Send`] (or, with `now`, [`Self::SendNow`]) carrying
    /// `files.upload` paths the hub hands the provider as real images.
    SendImages {
        text: String,
        images: Vec<String>,
        now: bool,
    },
    /// A change to the session's hub-owned message queue.
    Queue(crate::sessions::message_queue::Op),
    /// Allow once or deny, for the card the user saw (its `requestId`; see
    /// [`PendingRequestId`]; `None` when the card has none).
    Approve(bool, Option<PendingRequestId>),
    /// Deny the pending tool with a note the agent reads, so it can change
    /// course instead of guessing why. Codex also gets the note as a user
    /// message ("Denied …: note").
    DenyWithNote(String, Option<PendingRequestId>),
    /// Allow, and grant exactly one of the card's session-scoped "Always
    /// allow" options (`alwaysOption`). `label` is what the button said.
    AlwaysAllow {
        option: String,
        label: String,
        card: PendingRequestId,
    },
    /// Leave `emoji` on one of the agent's messages, or take the reaction
    /// there back (`sessions.react`). Starts no turn, answers no card.
    React {
        message: String,
        emoji: Option<String>,
    },
    /// Allow, once each, every approval named: the sessions of one project
    /// that ask the very same (`sessions.approveSame`).
    ApproveSame(Vec<(SessionId, PendingRequestId)>),
    Stop,
    /// Go on with a turn that was cut off, resuming its session first when
    /// it stopped.
    Continue,
    /// End an agent that answers nothing and start it again on the same
    /// conversation (`sessions.endAndResume`).
    EndAndResume,
    /// The same, signed in to another Claude account: the conversation goes
    /// on there with launch profile `profile`, called `name`.
    ContinueOnAccount {
        profile: String,
        name: String,
    },
    Answer(String, Option<PendingRequestId>),
    Answers(Vec<String>, Option<PendingRequestId>),
    Terminate,
    /// Summarise the conversation out of the context window now
    /// (`sessions.compact`), optionally steering what the summary keeps.
    Compact(String),
    /// The same for a Claude session no driver runs now: `/compact` as the
    /// user's message, which starts a paused one again and types it in a
    /// terminal.
    CompactByMessage,
    /// Codex: drop the turns from this user message on (`sessions.revert`);
    /// the conversation is re-read from the cut.
    Revert(String),
    /// Codex plan (collaboration) mode on, or off back to `posture` (the
    /// session's own access level), through `sessions.setPermissionMode`.
    SetPlanMode {
        plan: bool,
        posture: String,
    },
    /// Codex review of changes (`sessions.review`), inline in this thread.
    Review(crate::sessions::codex_extras::ReviewTarget),
    /// Set, pause/resume/complete or clear the thread's goal.
    Goal(crate::sessions::codex_extras::GoalChange),
    /// Codex on Windows: set its sandbox up (`sessions.windowsSandboxSetup`).
    SandboxSetup,
    /// Name the session on the hub (`sessions.rename`), for every client and,
    /// for Codex, its thread.
    Rename(String),
    /// Re-read the session's MCP servers (`sessions.mcpStatus`).
    McpStatus,
    /// Reconnect one MCP server (`sessions.mcpReconnect`).
    McpReconnect(String),
    /// Ask the CLI to turn fast mode on or off (`sessions.setFastMode`); the
    /// row's `fastMode` says what it did.
    SetFastMode(bool),
    SetModel {
        model: String,
        context_window: Option<u64>,
        /// Then also switch effort (`sessions.setEffort`, after the model call
        /// succeeds); `None` leaves the session's effort alone.
        effort: Option<String>,
    },
    /// Live reasoning-effort switch: Claude's `/effort` command or Codex's
    /// thread settings, chosen by the hub per provider.
    SetEffort(String),
    /// Live access-mode switch (`sessions.setPermissionMode`): the provider's
    /// wire id, verified by the daemon (Claude's shift+tab cycle, Codex's
    /// approval flag), and the label the notice names.
    SetPermission {
        mode: String,
        label: String,
    },
}

/// Stamp a card binding on decision and answer params. A card is the
/// session's `pendingRequestId` as the user saw it; `None` when the card has
/// none (hook approvals, older daemons): the hub then binds the decision to
/// the card shown when it arrives.
fn bound(mut params: Value, card: &Option<PendingRequestId>) -> Value {
    if let Some(card) = card {
        params["requestId"] = json!(card);
    }
    params
}

impl Action {
    /// The bus call this action makes for session `id`.
    pub fn wire(&self, id: &str) -> (&'static str, Value) {
        match self {
            Self::Terminate => (
                methods::SESSIONS_SIGNAL,
                json!({"sessionId":id,"signal":"SIGTERM"}),
            ),
            Self::Answers(answers, card) => (
                methods::SESSIONS_ANSWER,
                bound(
                    json!({"sessionId":id,"answers":answers,"answerKinds":vec!["text"; answers.len()]}),
                    card,
                ),
            ),
            Self::AlwaysAllow { option, card, .. } => (
                methods::SESSIONS_APPROVE,
                json!({"sessionId":id,"decision":"yes","alwaysOption":option,"requestId":card}),
            ),
            Self::ApproveSame(cards) => {
                let items: Vec<_> = cards
                    .iter()
                    .map(|(session, request)| json!({"sessionId":session,"requestId":request}))
                    .collect();
                (methods::SESSIONS_APPROVE_SAME, json!({"items":items}))
            }
            Self::Continue => (
                methods::SESSIONS_SEND_MESSAGE,
                json!({"sessionId":id, "text":"continue", "resumePaused":true}),
            ),
            Self::EndAndResume => (methods::SESSIONS_END_AND_RESUME, json!({"sessionId":id})),
            Self::ContinueOnAccount { profile, .. } => (
                methods::SESSIONS_END_AND_RESUME,
                json!({"sessionId":id, "profileId":profile}),
            ),
            Self::Compact(instructions) => {
                let mut params = json!({"sessionId":id});
                if !instructions.trim().is_empty() {
                    params["instructions"] = json!(instructions.trim());
                }
                (methods::SESSIONS_COMPACT, params)
            }
            Self::CompactByMessage => (
                methods::SESSIONS_SEND_MESSAGE,
                json!({"sessionId":id, "text":"/compact", "resumePaused":true}),
            ),
            Self::Revert(uuid) => (
                methods::SESSIONS_REVERT,
                json!({"sessionId":id,"userMessageId":uuid}),
            ),
            Self::SetPlanMode { plan, posture } => (
                methods::SESSIONS_SET_PERMISSION_MODE,
                json!({"sessionId":id,"mode":if *plan { "plan" } else { posture.as_str() }}),
            ),
            Self::Review(target) => (
                methods::SESSIONS_REVIEW,
                json!({"sessionId":id,"target":target.wire().unwrap_or(Value::Null)}),
            ),
            Self::Goal(change) => change.wire(id),
            Self::SandboxSetup => (
                methods::SESSIONS_WINDOWS_SANDBOX_SETUP,
                json!({"sessionId":id}),
            ),
            Self::Rename(name) => (
                methods::SESSIONS_RENAME,
                json!({"sessionId":id,"name":name.trim()}),
            ),
            Self::McpStatus => (methods::SESSIONS_MCP_STATUS, json!({"sessionId":id})),
            Self::McpReconnect(server) => (
                methods::SESSIONS_MCP_RECONNECT,
                json!({"sessionId":id,"server":server}),
            ),
            Self::SetFastMode(enabled) => (
                methods::SESSIONS_SET_FAST_MODE,
                json!({"sessionId":id,"enabled":enabled}),
            ),
            Self::SetModel {
                model,
                context_window,
                ..
            } => (
                methods::SESSIONS_SET_MODEL,
                json!({"sessionId":id,"model":model,"modelIdentity":model,"contextWindow":context_window}),
            ),
            Self::SetEffort(effort) => (
                methods::SESSIONS_SET_EFFORT,
                json!({"sessionId":id,"effort":effort}),
            ),
            Self::SetPermission { mode, .. } => (
                methods::SESSIONS_SET_PERMISSION_MODE,
                json!({"sessionId":id,"mode":mode}),
            ),
            // `resumePaused`: the user typed it, so a session the closing
            // app paused may resume with it; nobody else's message does that.
            Self::Send(text) => (
                methods::SESSIONS_SEND_MESSAGE,
                json!({"sessionId":id, "text":text, "resumePaused":true}),
            ),
            Self::SendNow(text) => (
                methods::SESSIONS_SEND_MESSAGE,
                json!({"sessionId":id, "text":text, "resumePaused":true, "delivery":"now"}),
            ),
            Self::SendImages { text, images, now } => {
                let mut params = json!({"sessionId":id, "text":text, "resumePaused":true,
                    "images": images.iter().map(|path| json!({"path":path})).collect::<Vec<_>>()});
                if *now {
                    params["delivery"] = json!("now");
                }
                (methods::SESSIONS_SEND_MESSAGE, params)
            }
            Self::Queue(op) => op.wire(id),
            Self::DenyWithNote(reason, card) => (
                methods::SESSIONS_APPROVE,
                bound(
                    json!({"sessionId":id, "decision":"no", "reason":reason}),
                    card,
                ),
            ),
            Self::Approve(yes, card) => (
                methods::SESSIONS_APPROVE,
                bound(
                    json!({"sessionId":id, "decision":if *yes {"yes"} else {"no"}}),
                    card,
                ),
            ),
            Self::React { message, emoji } => (
                methods::SESSIONS_REACT,
                json!({"sessionId":id, "messageId":message, "emoji":emoji}),
            ),
            Self::Stop => (
                methods::SESSIONS_SIGNAL,
                json!({"sessionId":id, "signal":"SIGINT"}),
            ),
            Self::Answer(text, card) => (
                methods::SESSIONS_ANSWER,
                bound(
                    json!({"sessionId":id, "text":text,"answers":[text],"answerKinds":["text"]}),
                    card,
                ),
            ),
        }
    }

    /// The bus method this action calls, for hiding what the connection's
    /// access cannot use.
    pub fn method(&self) -> &'static str {
        self.wire("").0
    }

    /// A decision or answer bound to a card.
    pub fn card(&self) -> Option<&str> {
        match self {
            Self::Approve(_, card)
            | Self::DenyWithNote(_, card)
            | Self::Answer(_, card)
            | Self::Answers(_, card) => card.as_ref().map(PendingRequestId::as_str),
            Self::AlwaysAllow { card, .. } => Some(card.as_str()),
            _ => None,
        }
    }

    /// What a row of the list offers without opening its chat. Everything
    /// else acts on what the open chat shows.
    pub fn without_opening(&self) -> bool {
        matches!(self, Self::Stop | Self::Continue)
    }

    /// The message a send delivers to the transcript now.
    pub fn sent_text(&self) -> Option<&str> {
        match self {
            Self::Send(text) | Self::SendNow(text) | Self::SendImages { text, .. } => Some(text),
            _ => None,
        }
    }

    /// The composer draft this action carries away once it succeeds: a send,
    /// a draft put on the queue, or one that answered a waiting plan.
    pub fn draft_text(&self) -> Option<&str> {
        match self {
            Self::DenyWithNote(note, _) => Some(note),
            Self::Queue(crate::sessions::message_queue::Op::Add(text)) => Some(text),
            other => other.sent_text(),
        }
    }
}
