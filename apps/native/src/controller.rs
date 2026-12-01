//! A single background reducer owns network state. The UI receives coalesced,
//! immutable views; it never parses JSON or waits for I/O during rendering.
use crate::kernel::{PendingRequestId, Provider, SessionId, events, methods};
use anyhow::{Result, anyhow};
use futures_util::{
    StreamExt,
    future::{AbortHandle, Abortable, BoxFuture},
    stream::FuturesUnordered,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
    time::Duration,
};
use tokio::time::Instant;

pub use crate::launch::state::SpawnReceipt;
pub use crate::sessions::state::{ActionReceipt, ArchiveReceipt, ChildTarget, PendingMessage};
pub use crate::workspace::state::ProjectTouchReceipt;

use crate::{
    conversation::transcript::ConversationSnapshot,
    conversation::transcript::Delta,
    conversation::transcript::Fold,
    conversation::transcript::Transcript,
    launch::{Catalog, CatalogKey, LaunchProvider, Permission, absolute_directory, parse_models},
    sessions::session::Session,
    wire::backend::Backend,
    wire::bus::{Config, Event},
};

const MAX_SESSIONS: usize = 10_000;
/// How often a changed view is published to the UI (20 a second): each
/// publish clones the view and re-renders the window.
const FRAME_INTERVAL: Duration = Duration::from_millis(50);
/// Conversation items per page: opening a session reads only the newest page,
/// and each "earlier messages" step widens the window by one more.
pub const CONVERSATION_PAGE: usize = 200;

/// The notice when a send's images reached the agent only as file paths.
pub const IMAGES_AS_MARKERS: &str =
    "Images were sent as file paths; the agent reads them from disk.";

#[derive(Clone, Debug)]
pub enum Action {
    /// `agents.sendMessage` with the hub's default delivery: while a turn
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
    Stop,
    Answer(String, Option<PendingRequestId>),
    Answers(Vec<String>, Option<PendingRequestId>),
    Terminate,
    /// Summarise the conversation out of the context window now
    /// (`claude.compact`), optionally steering what the summary keeps.
    Compact(String),
    /// Codex: drop the turns from this user message on (`claude.revert`);
    /// the conversation is re-read from the cut.
    Revert(String),
    /// Codex plan (collaboration) mode on, or off back to `posture` (the
    /// session's `ask` / `yolo`), through `claude.setPermissionMode`.
    SetPlanMode {
        plan: bool,
        posture: String,
    },
    /// Codex review of changes (`agents.review`), inline in this thread.
    Review(crate::sessions::codex_extras::ReviewTarget),
    /// Set, pause/resume/complete or clear the thread's goal.
    Goal(crate::sessions::codex_extras::GoalChange),
    /// Codex on Windows: set its sandbox up (`agents.windowsSandboxSetup`).
    SandboxSetup,
    /// Name the session on the hub (`agents.rename`), for every client and,
    /// for Codex, its thread.
    Rename(String),
    /// Re-read the session's MCP servers (`sessions.mcpStatus`).
    McpStatus,
    /// Reconnect one MCP server (`claude.mcpReconnect`).
    McpReconnect(String),
    /// Ask the CLI to turn fast mode on or off (`claude.setFastMode`); the
    /// row's `fastMode` says what it did.
    SetFastMode(bool),
    SetModel {
        model: String,
        context_window: Option<u64>,
        /// Then also switch effort (`claude.setEffort`, after the model call
        /// succeeds); `None` leaves the session's effort alone.
        effort: Option<String>,
    },
    /// Live reasoning-effort switch: Claude's `/effort` command or Codex's
    /// thread settings, chosen by the hub per provider.
    SetEffort(String),
    /// Live access-mode switch (`claude.setPermissionMode`): the provider's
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
                methods::CLAUDE_SIGNAL,
                json!({"sessionId":id,"signal":"SIGTERM"}),
            ),
            Self::Answers(answers, card) => (
                methods::CLAUDE_ANSWER,
                bound(
                    json!({"sessionId":id,"answers":answers,"answerKinds":vec!["text"; answers.len()]}),
                    card,
                ),
            ),
            Self::AlwaysAllow { option, card, .. } => (
                methods::CLAUDE_APPROVE,
                json!({"sessionId":id,"decision":"yes","alwaysOption":option,"requestId":card}),
            ),
            Self::Compact(instructions) => {
                let mut params = json!({"sessionId":id});
                if !instructions.trim().is_empty() {
                    params["instructions"] = json!(instructions.trim());
                }
                (methods::CLAUDE_COMPACT, params)
            }
            Self::Revert(uuid) => (
                methods::CLAUDE_REVERT,
                json!({"sessionId":id,"userMessageId":uuid}),
            ),
            Self::SetPlanMode { plan, posture } => (
                methods::CLAUDE_SET_PERMISSION_MODE,
                json!({"sessionId":id,"mode":if *plan { "plan" } else { posture.as_str() }}),
            ),
            Self::Review(target) => (
                methods::AGENTS_REVIEW,
                json!({"sessionId":id,"target":target.wire().unwrap_or(Value::Null)}),
            ),
            Self::Goal(change) => change.wire(id),
            Self::SandboxSetup => (
                methods::AGENTS_WINDOWS_SANDBOX_SETUP,
                json!({"sessionId":id}),
            ),
            Self::Rename(name) => (
                methods::AGENTS_RENAME,
                json!({"sessionId":id,"name":name.trim()}),
            ),
            Self::McpStatus => (methods::SESSIONS_MCP_STATUS, json!({"sessionId":id})),
            Self::McpReconnect(server) => (
                methods::CLAUDE_MCP_RECONNECT,
                json!({"sessionId":id,"server":server}),
            ),
            Self::SetFastMode(enabled) => (
                methods::CLAUDE_SET_FAST_MODE,
                json!({"sessionId":id,"enabled":enabled}),
            ),
            Self::SetModel {
                model,
                context_window,
                ..
            } => (
                methods::CLAUDE_SET_MODEL,
                json!({"sessionId":id,"model":model,"modelIdentity":model,"contextWindow":context_window}),
            ),
            Self::SetEffort(effort) => (
                methods::CLAUDE_SET_EFFORT,
                json!({"sessionId":id,"effort":effort}),
            ),
            Self::SetPermission { mode, .. } => (
                methods::CLAUDE_SET_PERMISSION_MODE,
                json!({"sessionId":id,"mode":mode}),
            ),
            Self::Send(text) => (
                methods::AGENTS_SEND_MESSAGE,
                json!({"sessionId":id, "text":text}),
            ),
            Self::SendNow(text) => (
                methods::AGENTS_SEND_MESSAGE,
                json!({"sessionId":id, "text":text, "delivery":"now"}),
            ),
            Self::SendImages { text, images, now } => {
                let mut params = json!({"sessionId":id, "text":text,
                    "images": images.iter().map(|path| json!({"path":path})).collect::<Vec<_>>()});
                if *now {
                    params["delivery"] = json!("now");
                }
                (methods::AGENTS_SEND_MESSAGE, params)
            }
            Self::Queue(op) => op.wire(id),
            Self::DenyWithNote(reason, card) => (
                methods::CLAUDE_APPROVE,
                bound(
                    json!({"sessionId":id, "decision":"no", "reason":reason}),
                    card,
                ),
            ),
            Self::Approve(yes, card) => (
                methods::CLAUDE_APPROVE,
                bound(
                    json!({"sessionId":id, "decision":if *yes {"yes"} else {"no"}}),
                    card,
                ),
            ),
            Self::Stop => (
                methods::CLAUDE_SIGNAL,
                json!({"sessionId":id, "signal":"SIGINT"}),
            ),
            Self::Answer(text, card) => (
                methods::CLAUDE_ANSWER,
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

    /// The message a send delivers to the transcript now.
    pub fn sent_text(&self) -> Option<&str> {
        match self {
            Self::Send(text) | Self::SendNow(text) | Self::SendImages { text, .. } => Some(text),
            _ => None,
        }
    }

    /// The composer draft this action carries away once it succeeds: a send,
    /// or a draft put on the queue.
    pub fn draft_text(&self) -> Option<&str> {
        match self {
            Self::Queue(crate::sessions::message_queue::Op::Add(text)) => Some(text),
            other => other.sent_text(),
        }
    }
}

/// User-entered launch settings. Paths refer to the connected hub's machine.
#[derive(Clone, Debug, Default)]
pub struct NewSession {
    pub provider: Provider,
    pub cwd: String,
    pub label: String,
    pub model: String,
    pub message: String,
    pub context_window: Option<u64>,
    pub permission: Permission,
    /// Reasoning effort id; empty = the provider's default for the model.
    pub effort: String,
    pub resume_session_id: Option<String>,
}

impl NewSession {
    pub fn params(&self) -> Result<Value> {
        anyhow::ensure!(
            self.provider.launchable(),
            "Choose Claude, Codex, or Antigravity"
        );
        let cwd = self.cwd.trim();
        anyhow::ensure!(
            absolute_directory(cwd),
            "Enter an absolute project directory on the hub's machine"
        );
        anyhow::ensure!(
            self.message.len() <= 65536,
            "Initial message must be at most 64 KiB"
        );
        let mode = self.permission.wire(&self.provider)?;
        let mut params = json!({"provider":self.provider,"cwd":cwd,"transport":"stream",
            "skipPermissions":self.permission == Permission::FullAccess,"permissionMode":mode});
        if let Some(id) = &self.resume_session_id {
            params["resumeSessionId"] = json!(id);
        }
        if let Some(window) = self.context_window {
            anyhow::ensure!(
                window > 0 && !self.model.trim().is_empty(),
                "Choose a model for the context window"
            );
            params["contextWindow"] = json!(window);
        }
        let effort = self.effort.trim();
        if !effort.is_empty() {
            anyhow::ensure!(
                crate::launch::valid_effort(effort),
                "Choose an effort level from the list"
            );
            params["effort"] = json!(effort);
        }
        for (key, value) in [
            ("label", &self.label),
            ("model", &self.model),
            ("message", &self.message),
        ] {
            if !value.trim().is_empty() {
                params[key] = json!(value.trim());
            }
        }
        // No name given: ask the owning hub to name it after its first
        // exchange (`agents.autoTitle`). A typed label is never replaced.
        if self.label.trim().is_empty() {
            params["autoTitle"] = json!(true);
        }
        Ok(params)
    }
}

pub enum Command {
    /// Consume a rendered UI intent; this does not acknowledge a remote tool.
    ConsumeUiRequest(u64),
    /// Bound to the pause the user actually saw, never a future stop episode.
    ResumePowerPause(u64),
    Select(SessionId),
    OpenRecent(Box<Session>),
    Request(crate::features::Request),
    Act {
        session: SessionId,
        action: Action,
    },
    Refresh,
    /// Widen the selected conversation's window by one page of older items.
    LoadOlder,
    /// Re-read account usage now rather than at the next minute.
    RefreshUsage,
    /// Show a provider-native subagent's conversation as the chat (read-only),
    /// or return to its parent with `None`.
    ViewChild(Option<ChildTarget>),
    Create(NewSession),
    /// Continue a session with the other provider; see [`crate::launch::handoff`].
    Handoff(crate::launch::handoff::Request),
    LoadModels {
        key: CatalogKey,
        refresh: bool,
    },
    /// An agent's interactive shell; see [`crate::sessions::terminal`].
    Terminal(crate::sessions::terminal::Command),
    /// The Hosts view opened (`true`) or closed: while open, `host.*` and
    /// `queue.*` events are watched and folded into `TopologyState::hosts_live`, and
    /// a reconnect re-reads the snapshot. The view reads it itself.
    WatchHosts(bool),
}

/// What the UI renders: one slice per bounded context, each owned by its
/// context module (`docs/architecture/domain-model.md` §6).
#[derive(Clone, Debug, Default)]
pub struct View {
    pub sessions: crate::sessions::state::SessionsState,
    pub conversation: crate::conversation::state::ConversationState,
    pub launch: crate::launch::state::LaunchState,
    pub fleet: crate::fleet::state::FleetState,
    pub usage: crate::usage::state::UsageState,
    pub workspace: crate::workspace::state::WorkspaceState,
    pub topology: crate::topology::state::TopologyState,
    pub shell: crate::shell::state::ShellState,
    pub requests: BTreeMap<&'static str, crate::features::RequestState>,
}

impl View {
    /// The selected session's id as text.
    pub fn selected_id(&self) -> Option<&str> {
        self.sessions.selected.as_ref().map(SessionId::as_str)
    }

    /// Whether `id` is the selected session.
    pub fn is_selected(&self, id: &str) -> bool {
        self.selected_id() == Some(id)
    }

    /// Whether this connection's access tier includes `method`: controls it
    /// cannot use are hidden rather than refused after a click.
    pub fn may_call(&self, method: &str) -> bool {
        self.shell.may_call(method)
    }

    /// Where request `key` stands, whether its slot is typed (on a context's
    /// slice) or still keyed in [`Self::requests`].
    pub fn status(&self, key: &str) -> Option<crate::features::Status<'_>> {
        match self.slot(key) {
            Some(slot) => slot.status(),
            None => self
                .requests
                .get(key)
                .map(crate::features::RequestState::status),
        }
    }

    /// Request `key` is in flight.
    pub fn loading(&self, key: &str) -> bool {
        self.status(key).is_some_and(|s| s.loading)
    }

    /// Hold `state` in its request's slot, typed or keyed, as the controller
    /// does when a request finishes (tests and fixtures build views this way).
    pub fn put_request(&mut self, state: crate::features::RequestState) {
        let key = state.request.key();
        if matches!(key, "projects" | "project-save" | "project-touch") && state.error.is_none() {
            self.workspace
                .adopt_registry(crate::wire::dto::workspace::registry(&state.value));
        }
        match self.slot_mut(key) {
            Some(slot) => slot.put(state),
            None => {
                self.requests.insert(key, state);
            }
        }
    }

    /// The typed slot for request `key`, on whichever slice owns it.
    fn slot(&self, key: &str) -> Option<&dyn crate::features::AnySlot> {
        None.or_else(|| self.fleet.slot(key))
            .or_else(|| self.topology.slot(key))
            .or_else(|| self.workspace.slot(key))
            .or_else(|| self.sessions.slot(key))
            .or_else(|| self.launch.slot(key))
            .or_else(|| self.shell.slot(key))
    }

    /// [`Self::slot`], to drive.
    fn slot_mut(&mut self, key: &str) -> Option<&mut dyn crate::features::AnySlot> {
        None.or(self.fleet.slot_mut(key))
            .or(self.topology.slot_mut(key))
            .or(self.workspace.slot_mut(key))
            .or(self.sessions.slot_mut(key))
            .or(self.launch.slot_mut(key))
            .or(self.shell.slot_mut(key))
    }

    /// Every typed slot's key.
    fn slot_keys() -> impl Iterator<Item = &'static str> {
        [
            crate::fleet::state::FleetState::SLOT_KEYS,
            crate::topology::state::TopologyState::SLOT_KEYS,
            crate::workspace::state::WorkspaceState::SLOT_KEYS,
            crate::sessions::state::SessionsState::SLOT_KEYS,
            crate::launch::state::LaunchState::SLOT_KEYS,
            crate::shell::state::ShellState::SLOT_KEYS,
        ]
        .into_iter()
        .flatten()
        .copied()
    }
}

/// One entry of a hello's method list: `*` (everything), an exact method, or
/// a namespace wildcard such as `git.*` (every `git.` method, not `git` or
/// `gitx.status`).
pub fn method_matches(pattern: &str, method: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some("") => true,
        Some(prefix) if prefix.ends_with('.') => {
            method.len() > prefix.len() && method.starts_with(prefix)
        }
        _ => pattern == method,
    }
}

/// The method list a hub's `hello` frame carries, if it carries one.
pub fn hello_methods(hello: &Value) -> Option<Vec<String>> {
    hello["methods"].as_array().map(|list| {
        list.iter()
            .filter_map(Value::as_str)
            .take(4096)
            .map(str::to_owned)
            .collect()
    })
}

#[cfg(test)]
mod republish_tests {
    use super::*;

    fn controller_loop() -> ControllerLoop {
        let config = crate::wire::bus::Config::new("ws://127.0.0.1:9/bus".into(), None).unwrap();
        ControllerLoop::new(Backend::connect(config).0)
    }

    fn data(topic: &str, data: Value) -> Event {
        Event::Data {
            topic: topic.into(),
            data,
            hub: None,
        }
    }

    /// Only a change republishes: a repeated snapshot and terminal bytes
    /// (which wake the window through the feed) leave the view alone.
    #[tokio::test]
    async fn repeated_snapshots_and_terminal_output_do_not_republish() {
        let mut ctl = controller_loop();
        let snapshot = json!({"sessionId":"a","label":"One","mode":"working"});
        ctl.event(data("agent.snapshot", snapshot.clone())).await;
        assert!(ctl.fleet_dirty);
        (ctl.dirty, ctl.fleet_dirty) = (false, false);

        ctl.event(data("agent.snapshot", snapshot)).await;
        assert!(!ctl.dirty && !ctl.fleet_dirty, "same snapshot");

        ctl.event(data(
            "agent.snapshot",
            json!({"sessionId":"a","label":"Two"}),
        ))
        .await;
        assert!(ctl.fleet_dirty, "a changed label republishes");
        (ctl.dirty, ctl.fleet_dirty) = (false, false);

        ctl.event(data("pty.bytes.shell", json!("aGk="))).await;
        assert!(!ctl.dirty && !ctl.fleet_dirty, "terminal output");
    }

    /// The window's wake loop holds the feed from the channel's first view,
    /// published before any controller loop exists; the loop must queue into it.
    #[tokio::test]
    async fn loop_queues_output_into_the_feed_the_window_waits_on() {
        let (controller, commands, updates) = Controller::channels();
        let waited_on = controller.views.borrow().sessions.terminal_feed.clone();
        let config = crate::wire::bus::Config::new("ws://127.0.0.1:9/bus".into(), None).unwrap();
        let (sender, events) = async_channel::unbounded();
        drop(sender);
        // A closed event stream publishes once and stops.
        ControllerLoop::new(Backend::connect(config).0)
            .run(events, commands, updates)
            .await;
        assert!(Arc::ptr_eq(
            &controller.views.borrow().sessions.terminal_feed,
            &waited_on
        ));
    }

    /// Typing settles one input call per key; a delivered key, a resize and
    /// a keepalive leave the view alone, and a failed delivery still shows.
    #[tokio::test]
    async fn delivered_terminal_input_does_not_republish() {
        let mut ctl = controller_loop();
        ctl.shells.insert(
            "a".into(),
            Shell {
                id: Some("shell".into()),
                cwd: "/work".into(),
                wanted: true,
                attached: true,
                generation: 1,
                input: Vec::new(),
                input_busy: true,
                size: (100, 24),
                resize_pending: false,
                resize_busy: true,
                last_keepalive: Instant::now(),
            },
        );
        let epoch = ctl.epoch;
        for step in [
            ShellStep::Input(Ok(json!({"ok":true}))),
            ShellStep::Resized,
            ShellStep::Keepalive(Ok(json!({"ok":true}))),
        ] {
            ctl.complete(Completion::Terminal(epoch, "a".into(), 1, step))
                .await;
            assert!(!ctl.dirty && !ctl.fleet_dirty);
        }
        assert!(!ctl.shells["a"].input_busy && !ctl.shells["a"].resize_busy);

        ctl.complete(Completion::Terminal(
            epoch,
            "a".into(),
            1,
            ShellStep::Input(Err(anyhow!("closed"))),
        ))
        .await;
        assert!(ctl.dirty, "a failed delivery is shown");
        assert!(
            ctl.view.sessions.terminals["a"]
                .error
                .as_deref()
                .is_some_and(|e| e.starts_with("Input was not delivered"))
        );
        ctl.dirty = false;
        // The next delivered key clears that error, which is a change.
        ctl.complete(Completion::Terminal(
            epoch,
            "a".into(),
            1,
            ShellStep::Input(Ok(json!({"ok":true}))),
        ))
        .await;
        assert!(ctl.dirty && ctl.view.sessions.terminals["a"].error.is_none());
    }

    /// A hub's alias-version guess lasts as long as that hub's connection:
    /// leaving it or reconnecting forgets it, and a late seed from a hub
    /// already left teaches nothing.
    #[tokio::test]
    async fn a_hubs_alias_guesses_end_with_its_connection() {
        let name = || crate::launch::model_catalog::model_display_name("haiku");
        let seed =
            |epoch| Completion::ModelSeed(epoch, Ok(vec![("haiku".into(), "Haiku 7.3".into())]));
        let mut ctl = controller_loop();
        let left = ctl.epoch;
        ctl.complete(seed(left)).await;
        assert_eq!(name(), "Haiku 7.3");
        ctl.disconnected("gone".into(), false);
        assert_eq!(name(), "Haiku");
        ctl.complete(seed(left)).await;
        assert_eq!(name(), "Haiku", "a late seed from the hub that was left");
        ctl.event(Event::Connected).await;
        ctl.complete(seed(left)).await;
        assert_eq!(name(), "Haiku", "a late seed after the next connect");
        ctl.complete(seed(ctl.epoch)).await;
        assert_eq!(name(), "Haiku 7.3");
        // A reconnect without a disconnect first forgets it as well.
        ctl.event(Event::Connected).await;
        assert_eq!(name(), "Haiku");
    }
}

#[cfg(test)]
mod access_tests {
    use super::*;

    #[test]
    fn hello_lists_methods_and_wildcards_match_whole_namespaces() {
        assert_eq!(
            hello_methods(&json!({"op":"hello","methods":["agents.*","claude.approve",3]})),
            Some(vec!["agents.*".to_owned(), "claude.approve".to_owned()])
        );
        assert_eq!(hello_methods(&json!({"op":"hello"})), None);
        let view = |methods: Option<Vec<&str>>| View {
            shell: crate::shell::state::ShellState {
                methods: methods.map(|m| Arc::new(m.into_iter().map(str::to_owned).collect())),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(
            view(None).may_call("claude.compact"),
            "unknown tier: offered"
        );
        assert!(view(Some(vec!["*"])).may_call("agents.fork"));
        let triage = view(Some(vec!["claude.approve", "agents.*"]));
        assert!(triage.may_call("claude.approve"));
        assert!(triage.may_call("agents.fork"));
        assert!(!triage.may_call("agents"));
        assert!(!triage.may_call("agentsx.fork"));
        assert!(!triage.may_call("claude.compact"));
        assert!(!view(Some(vec![])).may_call("claude.approve"));
        assert!(method_matches("git.*", "git.status"));
        assert!(!method_matches("git.*", "git."));
        assert!(!method_matches("claude.approve*", "claude.approveAll"));
    }
}

#[derive(Clone)]
pub struct Controller {
    commands: tokio::sync::mpsc::Sender<Command>,
    pub views: tokio::sync::watch::Receiver<Arc<View>>,
}

impl Controller {
    pub(crate) fn channels() -> (
        Self,
        tokio::sync::mpsc::Receiver<Command>,
        tokio::sync::watch::Sender<Arc<View>>,
    ) {
        let (commands, incoming) = tokio::sync::mpsc::channel(32);
        let (updates, views) = tokio::sync::watch::channel(Arc::new(View::default()));
        (Self { commands, views }, incoming, updates)
    }

    /// UI fixtures use the same bounded commands and latest-state channel.
    #[cfg(feature = "ui-tests")]
    pub fn test_channels() -> (
        Self,
        tokio::sync::mpsc::Receiver<Command>,
        tokio::sync::watch::Sender<Arc<View>>,
    ) {
        Self::channels()
    }

    /// Attach within an existing runtime (protocol tests and headless harness).
    /// The desktop uses EmbeddedBackend to own its runtime off the UI thread.
    pub fn start(config: Config) -> Self {
        let (controller, incoming, updates) = Self::channels();
        tokio::spawn(async move {
            let (backend, events) = Backend::connect(config);
            Self::run(backend, events, incoming, updates).await;
        });
        controller
    }

    pub(crate) async fn run(
        backend: Backend,
        events: async_channel::Receiver<Event>,
        incoming: tokio::sync::mpsc::Receiver<Command>,
        updates: tokio::sync::watch::Sender<Arc<View>>,
    ) {
        ControllerLoop::new(backend)
            .run(events, incoming, updates)
            .await;
    }

    pub fn command(&self, command: Command) -> Result<()> {
        let command = match command {
            Command::Refresh => {
                let view = self.views.borrow();
                if view.shell.power_paused {
                    Command::ResumePowerPause(view.shell.power_pause_generation)
                } else {
                    Command::Refresh
                }
            }
            other => other,
        };
        self.commands
            .try_send(command)
            .map_err(|_| anyhow!("Client busy or stopped; action was not queued"))
    }
}

enum Completion {
    /// (epoch, selection, the `beforeSeq` asked for, the page).
    Older(u64, u64, u64, Result<Value>),
    Request(u64, u64, crate::features::Request, Result<Value>),
    Models(u64, u64, Result<Vec<crate::launch::ModelChoice>>),
    /// The Claude catalog read at connect: its (alias, label) version guesses.
    ModelSeed(u64, Result<Vec<(String, String)>>),
    Spawn(u64, NewSession, Option<HandoffSpawn>, Result<Value>),
    HandoffBrief(u64, crate::launch::handoff::Request, Result<Value>),
    Fleet(u64, Result<Value>),
    Usage(u64, Result<Value>),
    Installed(u64, Result<Value>),
    Child(u64, u64, Result<Value>),
    Conversation(u64, u64, Result<Value>),
    Action(u64, SessionId, Action, Result<Value>),
    /// (epoch, agent, shell generation, step)
    Terminal(u64, String, u64, ShellStep),
}

/// A successor launch's handoff: whose work it continues and its brief.
struct HandoffSpawn {
    source: SessionId,
    brief: crate::launch::handoff::Written,
}

enum ShellStep {
    Created(Result<Value>),
    Attached(Result<Value>),
    Input(Result<Value>),
    Resized,
    Keepalive(Result<Value>),
}

/// Loop-side bookkeeping for one agent's shell; the window's projection is
/// `SessionsState::terminals`.
struct Shell {
    id: Option<String>,
    cwd: String,
    /// The window shows this terminal: keep its output streaming.
    wanted: bool,
    attached: bool,
    /// Bumped when the shell is replaced; older completions are ignored.
    generation: u64,
    input: Vec<u8>,
    input_busy: bool,
    size: (u16, u16),
    resize_pending: bool,
    resize_busy: bool,
    last_keepalive: Instant,
}

/// A transcript left by a parent/child switch in this connection epoch. Going
/// back shows it at once while the usual fenced read reconciles it in place.
struct Held {
    epoch: u64,
    transcript: Transcript,
    /// The parent's conversation window, so its reconciling read keeps any
    /// pages the user had loaded.
    limit: usize,
}

/// Children held for quick return (newest last), and their retained text.
const MAX_HELD_CHILDREN: usize = 8;
const MAX_HELD_BYTES: usize = 16 * 1024 * 1024;

/// Keyboard input is batched per call; this much may queue behind a slow hub.
const MAX_TERMINAL_INPUT: usize = 1024 * 1024;
const TERMINAL_KEEPALIVE: Duration = Duration::from_secs(8);

struct ControllerLoop {
    backend: Backend,
    view: View,
    sessions: BTreeMap<SessionId, Session>,
    in_flight: FuturesUnordered<BoxFuture<'static, Completion>>,
    epoch: u64,
    archive_resync: bool,
    /// The next `sessionOpen` document is adopted whatever its version: set
    /// on connect, since a restarted hub may count versions from zero again.
    open_resync: bool,
    unseen_resync: bool,
    selection: u64,
    fleet_pending: bool,
    fleet_overlay: BTreeMap<String, Value>,
    conversation_pending: bool,
    /// The (epoch, selection) an older-page read is in flight for.
    older_read: Option<(u64, u64)>,
    /// False once a hub answered a `beforeSeq` read without the echo: it has
    /// no cursor, so older pages come from re-reading a larger window.
    cursor_paging: bool,
    /// Items requested for the selected conversation (newest first).
    conversation_limit: usize,
    buffered: Vec<Delta>,
    buffered_bytes: usize,
    resync_after_read: bool,
    /// A reset arrived during the read: its snapshot may be the old
    /// generation, so live deltas wait for the re-read.
    reset_pending: bool,
    push_ready: bool,
    dirty: bool,
    fleet_dirty: bool,
    action_number: u64,
    /// Projects have been read: `projectGroups.changed` is subscribed.
    groups_watch: bool,
    /// The Hosts view is open: `host.*` and `queue.*` are subscribed.
    hosts_watch: bool,
    catalog_number: u64,
    catalog_abort: Option<AbortHandle>,
    /// The last loaded catalog per provider. The view shows one at a time, and
    /// switching provider (or a Codex project) used to discard it and wait on
    /// a fresh list. The engine's list does not depend on the project, so one
    /// per provider is reused for any.
    catalogs: BTreeMap<Provider, Catalog>,
    /// [`crate::launch::model_catalog::alias_versions_generation`] the Claude catalogs were
    /// last named at.
    alias_generation: u64,
    request_aborts: BTreeMap<&'static str, AbortHandle>,
    created_row: Option<Value>,
    last_fleet: Instant,
    last_conversation: Instant,
    usage_pending: bool,
    last_usage: Instant,
    installed_pending: bool,
    last_installed: Instant,
    child_pending: bool,
    /// The (seq, items) of the subagent transcript last folded: a poll that
    /// read the same one changes nothing and republishes nothing.
    child_seen: Option<(u64, usize)>,
    last_child: Instant,
    held_parent: Option<(SessionId, Held)>,
    held_children: VecDeque<(ChildTarget, Held)>,
    shells: BTreeMap<String, Shell>,
    /// Shell ids replaced or ended in this run; their rows stay hidden.
    retired_shells: BTreeSet<String>,
    shell_generation: u64,
    /// When this connection came up, and which first replies since then have
    /// been logged, so the native log shows how long the window waited.
    connected_at: Instant,
    first_replies: BTreeSet<&'static str>,
}

impl ControllerLoop {
    fn new(backend: Backend) -> Self {
        let can_resume_power_pause = backend.can_resume_power_pause();
        Self {
            backend,
            view: View {
                shell: crate::shell::state::ShellState {
                    can_resume_power_pause,
                    ..Default::default()
                },
                ..Default::default()
            },
            sessions: BTreeMap::new(),
            in_flight: FuturesUnordered::new(),
            epoch: 0,
            archive_resync: true,
            open_resync: true,
            unseen_resync: true,
            selection: 0,
            fleet_pending: false,
            fleet_overlay: BTreeMap::new(),
            conversation_pending: false,
            older_read: None,
            cursor_paging: true,
            conversation_limit: CONVERSATION_PAGE,
            buffered: Vec::new(),
            buffered_bytes: 0,
            resync_after_read: false,
            reset_pending: false,
            push_ready: false,
            dirty: false,
            fleet_dirty: false,
            action_number: 0,
            groups_watch: false,
            hosts_watch: false,
            catalog_number: 0,
            catalog_abort: None,
            catalogs: BTreeMap::new(),
            alias_generation: crate::launch::model_catalog::alias_versions_generation(),
            request_aborts: BTreeMap::new(),
            created_row: None,
            last_fleet: Instant::now(),
            last_conversation: Instant::now(),
            usage_pending: false,
            last_usage: Instant::now(),
            installed_pending: false,
            last_installed: Instant::now(),
            child_pending: false,
            child_seen: None,
            last_child: Instant::now(),
            held_parent: None,
            held_children: VecDeque::new(),
            shells: BTreeMap::new(),
            retired_shells: BTreeSet::new(),
            shell_generation: 0,
            connected_at: Instant::now(),
            first_replies: BTreeSet::new(),
        }
    }

    /// Logs the first `what` reply after a connect: its round trip and how
    /// long after the connect it landed.
    fn log_first_reply(&mut self, what: &'static str, requested: Instant) {
        if self.first_replies.insert(what) {
            tracing::info!(
                reply = what,
                round_trip_ms = requested.elapsed().as_millis() as u64,
                since_connect_ms = self.connected_at.elapsed().as_millis() as u64,
                "first reply after connect"
            );
        }
    }

    async fn run(
        mut self,
        events: async_channel::Receiver<Event>,
        mut commands: tokio::sync::mpsc::Receiver<Command>,
        updates: tokio::sync::watch::Sender<Arc<View>>,
    ) {
        // The window waits on the feed it found in the channel, which it may
        // have read before this loop's first publish (the embedded hub
        // starts after the window opens). Queue output into that same feed,
        // or the window only drains a terminal when something else
        // republishes the view.
        self.view.sessions.terminal_feed = updates.borrow().sessions.terminal_feed.clone();
        let mut frame = tokio::time::interval(FRAME_INTERVAL);
        frame.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut maintenance = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    Some(command) => {
                        let _timer = crate::shell::perf::COMMAND.time();
                        self.handle_command(command).await
                    }
                    None => break,
                },
                event = events.recv() => match event {
                    Ok(event) => {
                        let _timer = crate::shell::perf::EVENT.time();
                        self.event(event).await
                    }
                    Err(_) => {
                        if self.view.shell.connected {
                            self.disconnected("Backend event stream closed".into(), false);
                        }
                        if self.fleet_dirty {
                            self.view.sessions.roster = self.session_list();
                        }
                        updates.send_replace(Arc::new(self.view.clone()));
                        break;
                    }
                },
                Some(result) = self.in_flight.next(), if !self.in_flight.is_empty() => {
                    let _timer = crate::shell::perf::COMPLETION.time();
                    self.complete(result).await
                }
                _ = frame.tick(), if self.dirty || self.fleet_dirty => {
                    let _timer = crate::shell::perf::PUBLISH.time();
                    self.publish(&updates)
                }
                _ = maintenance.tick() => {
                    let _timer = crate::shell::perf::MAINTAIN.time();
                    self.maintain()
                }
            }
        }
        // Dropping in-flight calls and the bus closes pending calls and releases subscriptions.
    }

    async fn handle_command(&mut self, command: Command) {
        match command {
            Command::Select(id) if self.sessions.contains_key(&id) => self.select(Some(id)).await,
            Command::OpenRecent(session) => {
                let id = session.id.clone();
                self.sessions.entry(id.clone()).or_insert(*session);
                self.fleet_dirty = true;
                self.select(Some(id)).await;
            }
            Command::ConsumeUiRequest(number) => {
                self.view.shell.ui_requests.retain(|r| r.number != number);
                self.dirty = true;
            }
            Command::Request(request) => {
                // Project changes made elsewhere are watched once projects
                // have been read.
                use crate::features::Request as R;
                let groups = !self.groups_watch
                    && matches!(request, R::ProjectGroups)
                    && self.view.may_call(methods::PROJECT_GROUPS_LIST);
                self.request(request);
                self.groups_watch |= groups;
                if groups {
                    self.subscribe().await;
                }
            }
            Command::Act { session, action } => self.act(session, action),
            Command::Create(request) => self.create(request),
            Command::Handoff(request) => self.handoff(request),
            Command::LoadModels { key, refresh } => self.load_models(key, refresh),
            Command::ResumePowerPause(generation) => {
                if self.view.shell.power_paused
                    && self.view.shell.power_pause_generation == generation
                {
                    match self.backend.resume_power_pause() {
                        Ok(()) => {
                            self.view.shell.power_paused = false;
                            self.view.shell.notice = "Reconnecting at your request…".into();
                        }
                        Err(error) => self.view.shell.notice = error.to_string(),
                    }
                    self.dirty = true;
                }
            }
            Command::RefreshUsage => self.fetch_usage(true),
            Command::WatchHosts(watch) => {
                if watch != self.hosts_watch {
                    self.hosts_watch = watch;
                    if !watch {
                        self.view.topology.hosts_live = Default::default();
                        self.dirty = true;
                    }
                    self.subscribe().await;
                }
            }
            Command::Terminal(command) => self.terminal(command).await,
            Command::ViewChild(target) => self.view_child(target).await,
            Command::LoadOlder => {
                if self.view.conversation.transcript.has_older
                    && !self.conversation_pending
                    && !self.older_pending()
                {
                    self.view.conversation.loading_older = true;
                    // Ask for the page before the window held; without a
                    // cursor (an older hub, or a window no longer held whole)
                    // re-read a larger window instead.
                    match self
                        .view
                        .conversation
                        .transcript
                        .page_cursor()
                        .filter(|_| self.cursor_paging)
                    {
                        Some(before) => self.fetch_older(before),
                        None => {
                            self.conversation_limit += CONVERSATION_PAGE;
                            self.fetch_conversation();
                        }
                    }
                    self.dirty = true;
                }
            }
            Command::Refresh => {
                self.view.conversation.loading =
                    self.view.shell.connected && self.view.sessions.selected.is_some();
                self.fetch_fleet();
                if self.view.sessions.child.is_some() {
                    self.fetch_child();
                } else {
                    self.fetch_conversation();
                }
                self.dirty = true;
            }
            _ => {}
        }
    }

    /// Queue a backend call whose completion the loop handles. It is spawned
    /// so it starts now: the loop polls `in_flight` only between events, and the
    /// connect handler awaits a subscribe and terminal attaches first, which
    /// held the first fleet and usage reads back. Dropping `in_flight` (a
    /// disconnect, the loop ending) still cancels it.
    fn push_in_flight(&mut self, call: BoxFuture<'static, Completion>) {
        struct AbortOnDrop(tokio::task::AbortHandle);
        impl Drop for AbortOnDrop {
            fn drop(&mut self) {
                self.0.abort();
            }
        }
        let handle = tokio::spawn(call);
        let abort = AbortOnDrop(handle.abort_handle());
        self.in_flight.push(Box::pin(async move {
            let _abort = abort;
            match handle.await {
                Ok(completion) => completion,
                Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
                // Cancelled only by dropping this future, which is then gone.
                Err(_) => std::future::pending().await,
            }
        }));
    }

    /// Sends the latest view, replacing it even when no window is open.
    fn publish(&mut self, updates: &tokio::sync::watch::Sender<Arc<View>>) {
        if self.fleet_dirty {
            self.view.sessions.roster = self.session_list();
            self.fleet_dirty = false;
        }
        self.reconcile_messages();
        self.rename_aliases();
        updates.send_replace(Arc::new(self.view.clone()));
        self.dirty = false;
    }

    /// A seed or a session just said what an alias means ("Opus" → "Opus
    /// 5.5"): rename the cached Claude catalogs so the model menus rebuild.
    /// Everything else names models as it draws.
    fn rename_aliases(&mut self) {
        let generation = crate::launch::model_catalog::alias_versions_generation();
        if generation == self.alias_generation {
            return;
        }
        self.alias_generation = generation;
        let claude = |catalog: &&mut Catalog| catalog.key.provider.is_claude();
        for catalog in self.catalogs.values_mut().filter(claude) {
            crate::launch::relabel_claude_models(&mut catalog.models);
        }
        if self.view.launch.catalog.key.provider.is_claude() {
            crate::launch::relabel_claude_models(&mut self.view.launch.catalog.models);
        }
    }

    /// Read the Claude catalog once per connect, whatever screen is open:
    /// its labels carry the hub's guess at each alias's version, so names
    /// read "Opus 5.5" from the start instead of after the first report.
    fn fetch_model_seed(&mut self) {
        let backend = self.backend.clone();
        let epoch = self.epoch;
        self.push_in_flight(Box::pin(async move {
            let key = CatalogKey {
                provider: Provider::Claude,
                cwd: String::new(),
            };
            let result = backend
                .models(&key)
                .await
                .and_then(|value| crate::launch::claude_alias_guesses(&value));
            Completion::ModelSeed(epoch, result)
        }));
    }

    /// Once a second: slow fleet and usage reads, terminal keepalives, and
    /// conversation polling where there is no push feed.
    fn maintain(&mut self) {
        if !self.view.shell.connected {
            return;
        }
        if self.last_fleet.elapsed() >= Duration::from_secs(30) {
            self.fetch_fleet();
        }
        // The hub caches its report for 60s; polling at a quarter of that
        // picks up each new report within 15s instead of up to a minute late.
        if self.last_usage.elapsed() >= Duration::from_secs(15) {
            self.fetch_usage(false);
        }
        // Installs change rarely; this catches one made while the app runs.
        if self.last_installed.elapsed() >= Duration::from_secs(10 * 60) {
            self.fetch_installed();
        }
        self.keep_terminals_alive();
        // Ready suppresses fast polling. A slow reconciliation also repairs
        // a provider restart behind an otherwise healthy hub.
        let pace = if self.push_ready {
            Duration::from_secs(30)
        } else {
            Duration::from_secs(1)
        };
        if self.view.sessions.child.is_some() {
            // Subagent transcripts have no push feed: poll while it runs.
            if self.child_running() && self.last_child.elapsed() >= Duration::from_secs(2) {
                self.fetch_child();
            }
        } else if self.last_conversation.elapsed() >= pace {
            self.fetch_conversation();
        }
    }

    fn reconcile_messages(&mut self) {
        if self.view.conversation.loading {
            return;
        }
        let rows = &self.view.conversation.transcript.rows;
        let mut consumed_through: Option<usize> = None;
        self.view.sessions.pending_messages.retain_mut(|pending| {
            if self.view.sessions.selected.as_ref() != Some(&pending.session) {
                return true;
            }
            let start = match &pending.before {
                Some(anchor) => match anchor.locate(rows) {
                    Some(ix) => ix + 1,
                    None => return true,
                },
                None => 0,
            };
            let start = start.max(consumed_through.map_or(0, |ix| ix + 1));
            if let Some((ix, _)) = rows
                .iter()
                .enumerate()
                .skip(start)
                .find(|(_, r)| r.role == "You" && r.text == pending.text)
            {
                consumed_through = Some(ix);
                false
            } else {
                // Retain the consumed boundary across frames. Otherwise a second
                // identical queued send could reuse the first send's echo later.
                if let Some(ix) = consumed_through {
                    pending.before = crate::conversation::reading::Anchor::at(rows, ix);
                }
                true
            }
        });
    }

    fn request(&mut self, request: crate::features::Request) {
        if let crate::features::Request::SubagentHistory { session, agent } = &request
            && (self.view.sessions.selected.as_ref() != Some(session)
                || !self.sessions.get(session).is_some_and(|parent| {
                    parent.subagents.as_array().is_some_and(|children| {
                        children
                            .iter()
                            .any(|child| child["id"].as_str() == Some(agent.as_str()))
                    })
                }))
        {
            return;
        }
        if request.method().is_some_and(|m| !self.view.may_call(m))
            || !self.view.shell.connected && request.method().is_some()
        {
            return;
        }
        let key = request.key();
        // A write already on its way cannot be recalled: superseding it would
        // report "superseded" for a change the hub may still apply.
        if matches!(
            key,
            "upload"
                | "project-save"
                | "file-save"
                | "job-action"
                | "host-action"
                | "link-action"
                | "queue-submit"
                | "project-group-save"
                | "project-group-remove"
                | "task-stop"
                | "git-action"
                | "fork"
                | "rewind-files"
                | "pr-link"
                | "pr-action"
                | "session-cleanup"
                | "session-snooze"
                | "session-undo"
                | "session-forget"
                | "provider-cli-update-claude"
                | "provider-cli-update-codex"
                | "provider-cli-update-antigravity"
        ) && self.view.status(key).is_some_and(|s| {
            // A rewind PREVIEW changes nothing: a newer one (another message,
            // or a retry) supersedes it. Only a real rewind is never recalled.
            s.loading
                && !matches!(
                    &s.request,
                    crate::features::Request::RewindFiles { preview: true, .. }
                )
        }) {
            return;
        }
        self.action_number += 1;
        let number = self.action_number;
        // Each accepted touch keeps its own job. Jobs queue on the shared
        // per-hub FIFO transaction lock; never cancel an acknowledged launch's
        // recency update merely because another launch used the same slot.
        // Seen marks queue too: opening one session never recalls another's.
        let queued = matches!(
            key,
            "project-touch" | "archive-set" | "session-end" | "session-seen"
        );
        if !queued && let Some(abort) = self.request_aborts.remove(key) {
            abort.abort();
        }
        let (abort, registration) = AbortHandle::new_pair();
        if !queued {
            self.request_aborts.insert(key, abort);
        }
        // Re-checking the same folder keeps the last answer up (the New Agent
        // form asks on every open) instead of blanking it to a spinner.
        let keep = self.view.status(key).is_some_and(|before| {
            match (&request, before.request) {
                (
                    crate::features::Request::InspectProject { path },
                    crate::features::Request::InspectProject { path: was },
                ) => path == was && before.error.is_none(),
                // A refresh of the same pull request keeps its threads on screen.
                (
                    crate::features::Request::PrThreads { url },
                    crate::features::Request::PrThreads { url: was },
                ) => url == was,
                // Hosts' launch targets and project links stay on screen while a
                // re-read (another folder, a refresh, a link change) is running.
                (
                    crate::features::Request::QueueTargets { .. }
                    | crate::features::Request::ProjectLinks,
                    _,
                ) => before.error.is_none(),
                _ => false,
            }
        });
        match self.view.slot_mut(key) {
            Some(slot) => slot.begin(number, request.clone(), keep),
            None => {
                let previous = match self.view.requests.get(key) {
                    Some(before) if keep => before.value.clone(),
                    _ => Arc::new(Value::Null),
                };
                self.view.requests.insert(
                    key,
                    crate::features::RequestState {
                        number,
                        request: request.clone(),
                        loading: true,
                        value: previous,
                        error: None,
                    },
                );
            }
        }
        let backend = self.backend.clone();
        let epoch = self.epoch;
        self.push_in_flight(Box::pin(async move {
            let result = Abortable::new(request.run(&backend), registration)
                .await
                .unwrap_or_else(|_| Err(anyhow!("Request superseded")));
            Completion::Request(epoch, number, request, result)
        }));
        self.dirty = true;
    }

    fn load_models(&mut self, key: CatalogKey, refresh: bool) {
        if !key.provider.launchable() {
            return;
        }
        if self.view.launch.catalog.key != key {
            if let Some(abort) = self.catalog_abort.take() {
                abort.abort();
            }
            self.catalog_number += 1;
            self.view.launch.catalog = match self.catalogs.get(&key.provider) {
                Some(known) => Catalog {
                    key: key.clone(),
                    loading: false,
                    ..known.clone()
                },
                None => Catalog {
                    key: key.clone(),
                    ..Default::default()
                },
            };
            self.dirty = true;
        }
        // A reused list must not hide an unusable folder: the form still has
        // to say it is wrong instead of offering models for it.
        if !key.provider.is_claude() && !key.cwd.is_empty() && !absolute_directory(&key.cwd) {
            self.view.launch.catalog.error =
                Some("Enter an absolute project directory to load models.".into());
            self.view.launch.catalog.loading = false;
            self.dirty = true;
            return;
        }
        if self.view.launch.catalog.loading
            || (!refresh
                && self.view.launch.catalog.error.is_none()
                && !self.view.launch.catalog.models.is_empty())
        {
            return;
        }
        self.catalog_number += 1;
        if let Some(abort) = self.catalog_abort.take() {
            abort.abort();
        }
        self.view.launch.catalog.error = None;
        self.dirty = true;
        if !self.view.shell.connected
            || (!key.provider.is_claude() && !key.cwd.is_empty() && !absolute_directory(&key.cwd))
        {
            self.view.launch.catalog.loading = false;
            self.view.launch.catalog.error = Some(
                if !self.view.shell.connected {
                    "Connect to the hub to load models."
                } else {
                    "Enter an absolute project directory to load models."
                }
                .into(),
            );
            return;
        }
        self.view.launch.catalog.loading = true;
        let backend = self.backend.clone();
        let epoch = self.epoch;
        let number = self.catalog_number;
        let (abort, registration) = AbortHandle::new_pair();
        self.catalog_abort = Some(abort);
        self.push_in_flight(Box::pin(async move {
            let result = Abortable::new(backend.models(&key), registration)
                .await
                .unwrap_or_else(|_| Err(anyhow!("Model query superseded")))
                .and_then(|value| parse_models(&key.provider, value));
            Completion::Models(epoch, number, result)
        }));
    }

    fn fetch_fleet(&mut self) {
        if !self.view.shell.connected || self.fleet_pending {
            return;
        }
        self.fleet_pending = true;
        self.view.sessions.loading = true;
        self.dirty = true;
        self.fleet_overlay.clear();
        self.last_fleet = Instant::now();
        let backend = self.backend.clone();
        let epoch = self.epoch;
        // The hub's roster is the whole list: it keeps open (Paused) and
        // recently ended sessions itself, so nothing is read back by id here.
        self.push_in_flight(Box::pin(async move {
            Completion::Fleet(epoch, backend.snapshots().await)
        }));
    }

    /// Read account usage. `refresh` is a person asking for it: the hub
    /// re-reads every account instead of serving its cached report, and the
    /// request goes out even while a routine poll is in flight.
    fn fetch_usage(&mut self, refresh: bool) {
        if !self.view.shell.connected || (self.usage_pending && !refresh) {
            return;
        }
        self.usage_pending = true;
        self.last_usage = Instant::now();
        let backend = self.backend.clone();
        let epoch = self.epoch;
        self.push_in_flight(Box::pin(async move {
            let report = if refresh {
                backend.usage_refresh().await
            } else {
                backend.usage_report().await
            };
            Completion::Usage(epoch, report)
        }));
    }

    fn fetch_installed(&mut self) {
        if !self.view.shell.connected || self.installed_pending {
            return;
        }
        self.installed_pending = true;
        self.last_installed = Instant::now();
        let backend = self.backend.clone();
        let epoch = self.epoch;
        self.push_in_flight(Box::pin(async move {
            Completion::Installed(
                epoch,
                backend.call(methods::PROVIDERS_CHECK_ALL, json!({})).await,
            )
        }));
    }

    fn child_running(&self) -> bool {
        let Some(target) = &self.view.sessions.child else {
            return false;
        };
        self.sessions
            .get(&target.parent)
            .and_then(|s| s.subagents.as_array())
            .into_iter()
            .flatten()
            .find(|c| c["id"].as_str() == Some(target.agent.as_str()))
            .is_some_and(|c| {
                matches!(
                    c["status"].as_str(),
                    Some(
                        "running"
                            | "responding"
                            | "streaming"
                            | "working"
                            | "thinking"
                            | "background"
                    )
                )
            })
    }

    fn fetch_child(&mut self) {
        let Some(target) = self.view.sessions.child.clone() else {
            return;
        };
        if !self.view.shell.connected || self.child_pending {
            return;
        }
        self.child_pending = true;
        self.last_child = Instant::now();
        let backend = self.backend.clone();
        let (epoch, selection) = (self.epoch, self.selection);
        self.push_in_flight(Box::pin(async move {
            let result = backend
                .call(
                    methods::SESSIONS_SUBAGENT_CONVERSATION,
                    json!({"sessionId":target.parent,"agentId":target.agent}),
                )
                .await;
            Completion::Child(epoch, selection, result)
        }));
    }

    /// Enter or leave a subagent's conversation. Entering selects the parent
    /// first; the selection fence then drops any in-flight parent read, and
    /// parent deltas are ignored until the reader returns. A transcript held
    /// from an earlier switch shows at once; the read still runs and folds
    /// into it with the same identity-stable keys as a reseed.
    async fn view_child(&mut self, target: Option<ChildTarget>) {
        if target == self.view.sessions.child {
            return;
        }
        let other_parent = target
            .as_ref()
            .filter(|t| self.view.sessions.selected.as_ref() != Some(&t.parent));
        if other_parent.is_some_and(|t| !self.sessions.contains_key(&t.parent)) {
            return;
        }
        self.hold_transcript();
        if let Some(target) = &target
            && self.view.sessions.selected.as_ref() != Some(&target.parent)
        {
            self.select(Some(target.parent.clone())).await;
        }
        let entering = target.is_some();
        let held = self.take_held(target.as_ref());
        self.selection += 1;
        self.view.sessions.child = target;
        self.child_seen = None;
        self.view.conversation.loading = held.is_none();
        self.view.conversation.loading_older = false;
        if !entering {
            self.conversation_limit = held.as_ref().map_or(CONVERSATION_PAGE, |h| h.limit);
        }
        self.view.conversation.transcript = held.map(|h| h.transcript).unwrap_or_default();
        self.conversation_pending = false;
        self.child_pending = false;
        self.buffered.clear();
        self.buffered_bytes = 0;
        if entering {
            self.fetch_child();
        } else {
            self.fetch_conversation();
        }
        self.dirty = true;
    }

    /// Keep the settled transcript being left by a parent/child switch.
    fn hold_transcript(&mut self) {
        if self.view.conversation.loading || self.view.conversation.transcript.seq.is_none() {
            return;
        }
        let held = Held {
            epoch: self.epoch,
            transcript: self.view.conversation.transcript.clone(),
            limit: self.conversation_limit,
        };
        match self.view.sessions.child.clone() {
            None => {
                if let Some(id) = self.view.sessions.selected.clone() {
                    self.held_parent = Some((id, held));
                }
            }
            Some(child) => {
                self.held_children.retain(|(key, _)| *key != child);
                self.held_children.push_back((child, held));
                while self.held_children.len() > MAX_HELD_CHILDREN
                    || self
                        .held_children
                        .iter()
                        .map(|(_, h)| h.transcript.bytes)
                        .sum::<usize>()
                        > MAX_HELD_BYTES
                {
                    self.held_children.pop_front();
                }
            }
        }
    }

    /// The held transcript for the parent (`None`) or child about to show,
    /// only from this connection epoch and only for that exact owner.
    fn take_held(&mut self, target: Option<&ChildTarget>) -> Option<Held> {
        let epoch = self.epoch;
        self.held_children.retain(|(_, h)| h.epoch == epoch);
        let held = match target {
            Some(target) => {
                let ix = self.held_children.iter().position(|(k, _)| k == target)?;
                self.held_children.remove(ix).map(|(_, h)| h)
            }
            None => self
                .held_parent
                .take()
                .filter(|(id, _)| self.view.sessions.selected.as_ref() == Some(id))
                .map(|(_, h)| h),
        };
        held.filter(|h| h.epoch == epoch)
    }

    fn older_pending(&self) -> bool {
        self.older_read == Some((self.epoch, self.selection))
    }

    /// Read the page just older than the window held. Live deltas keep
    /// applying meanwhile: the page lands in front and moves no cursor.
    fn fetch_older(&mut self, before: u64) {
        if !self.view.shell.connected || self.view.sessions.child.is_some() {
            self.view.conversation.loading_older = false;
            return;
        }
        let Some(id) = self.view.sessions.selected.clone() else {
            self.view.conversation.loading_older = false;
            return;
        };
        let backend = self.backend.clone();
        let epoch = self.epoch;
        let selection = self.selection;
        self.older_read = Some((epoch, selection));
        self.push_in_flight(Box::pin(async move {
            Completion::Older(
                epoch,
                selection,
                before,
                backend
                    .conversation_before(id.as_str(), before, CONVERSATION_PAGE)
                    .await,
            )
        }));
    }

    fn fetch_conversation(&mut self) {
        if !self.view.shell.connected
            || self.conversation_pending
            || self.view.sessions.child.is_some()
        {
            return;
        }
        let Some(id) = self.view.sessions.selected.clone() else {
            return;
        };
        self.conversation_pending = true;
        self.buffered.clear();
        self.buffered_bytes = 0;
        self.resync_after_read = false;
        self.reset_pending = false;
        self.last_conversation = Instant::now();
        let backend = self.backend.clone();
        let epoch = self.epoch;
        let selection = self.selection;
        // Reconciliation and gap repairs re-read the same window, never the
        // whole retained log.
        let limit = Some(self.conversation_limit);
        self.push_in_flight(Box::pin(async move {
            Completion::Conversation(
                epoch,
                selection,
                backend.conversation(id.as_str(), limit).await,
            )
        }));
    }

    async fn select(&mut self, id: Option<SessionId>) {
        // Re-selecting the shown conversation (a reconnect, or an event-stream
        // lag reconciliation) re-reads it behind the rows already on screen
        // instead of blanking a reply mid-stream.
        let keep =
            id.is_some() && self.view.sessions.selected == id && self.view.sessions.child.is_none();
        self.selection += 1;
        self.view.sessions.selected = id;
        self.view.sessions.child = None;
        self.child_pending = false;
        self.child_seen = None;
        for key in [
            "history",
            "subagent-history",
            "changes",
            "diff",
            "card-diff",
            "file-preview",
        ] {
            self.view.requests.remove(key);
            if let Some(slot) = self.view.slot_mut(key) {
                slot.clear();
            }
            if let Some(abort) = self.request_aborts.remove(key) {
                abort.abort();
            }
        }
        if !keep {
            self.view.conversation.transcript = Transcript::default();
            self.conversation_limit = CONVERSATION_PAGE;
        }
        self.view.conversation.loading = self.view.sessions.selected.is_some()
            && self.view.conversation.transcript.rows.is_empty();
        self.view.conversation.loading_older = false;
        self.conversation_pending = false;
        self.push_ready = false;
        self.buffered.clear();
        self.subscribe().await;
        self.fetch_conversation();
        self.dirty = true;
    }

    /// Adopt a `sessionArchive` document unless an equal or newer one is
    /// already held (a reply can land after the change event it caused).
    fn apply_archive(&mut self, data: &Value) {
        let Ok(set) = crate::wire::dto::session_sets::archive_set(data) else {
            return;
        };
        if self.view.sessions.adopt_archive(set, self.archive_resync) {
            self.archive_resync = false;
            self.dirty = true;
        }
    }

    /// Adopt a `sessionSeen` document unless an equal or newer one is held,
    /// like [`Self::apply_archive`].
    fn apply_unseen(&mut self, data: &Value) {
        let Ok(set) = crate::wire::dto::session_sets::unseen_set(data) else {
            return;
        };
        if self.view.sessions.adopt_unseen(set, self.unseen_resync) {
            self.unseen_resync = false;
            self.dirty = true;
        }
    }

    /// Adopt a `sessionOpen` document unless an equal or newer one is held,
    /// like [`Self::apply_archive`]. Anything that is not the document shape
    /// (an older hub's error object, say) is ignored.
    fn apply_open(&mut self, data: &Value) {
        let Ok(set) = crate::wire::dto::session_sets::open_set(data) else {
            return;
        };
        if self.view.sessions.adopt_open(set, self.open_resync) {
            self.open_resync = false;
            self.dirty = true;
        }
    }

    /// Fold one older `sessions.history` page into the `recent` list, if
    /// that list still ends where the page was asked to continue from.
    fn append_history(&mut self, cursor: &str, page: &Value) {
        let Some(state) = self.view.requests.get_mut("recent") else {
            return;
        };
        if state.value["history"] != true || state.value["next"].as_str() != Some(cursor) {
            return;
        }
        let mut list = Value::clone(&state.value);
        let known: BTreeSet<String> = list["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| row["sessionId"].as_str().map(str::to_owned))
            .collect();
        if let Some(rows) = list["sessions"].as_array_mut() {
            rows.extend(
                page["sessions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|row| {
                        row["sessionId"]
                            .as_str()
                            .is_some_and(|id| !known.contains(id))
                    })
                    .cloned(),
            );
        }
        list["next"] = page["next"].clone();
        state.value = Arc::new(list);
        self.dirty = true;
    }

    /// A session deleted from history leaves every history list on screen,
    /// and its stopped sidebar row: the hub has forgotten it too.
    fn forget_history_row(&mut self, id: &str) {
        for key in ["recent", "recent-search"] {
            let Some(state) = self.view.requests.get_mut(key) else {
                continue;
            };
            let mut value = Value::clone(&state.value);
            let rows = if value.is_array() {
                value.as_array_mut()
            } else {
                value["sessions"].as_array_mut()
            };
            if let Some(rows) = rows {
                let before = rows.len();
                rows.retain(|row| row["sessionId"].as_str() != Some(id));
                if rows.len() != before {
                    state.value = Arc::new(value);
                }
            }
        }
        if self.sessions.get(id).is_some_and(Session::stopped) {
            self.sessions.remove(id);
            self.fleet_dirty = true;
        }
        self.dirty = true;
    }

    fn upsert(&mut self, data: &Value) {
        let Some(id) = crate::wire::dto::session_id(data) else {
            return;
        };
        if self.is_shell(id) {
            return;
        }
        if !self.sessions.contains_key(id) && self.sessions.len() >= MAX_SESSIONS {
            return;
        }
        let session = self.sessions.entry(id.into()).or_default();
        let before = session.clone();
        crate::wire::dto::merge_session_row(session, data);
        if *session != before {
            self.fleet_dirty = true;
        }
    }

    fn disconnected(&mut self, reason: String, power_paused: bool) {
        self.epoch += 1;
        // The hub that guessed the alias versions is gone; its guesses go too.
        crate::launch::model_catalog::forget_alias_guesses();
        self.view.shell.connected = false;
        self.view.shell.ui_requests.clear();
        const LOST: &str = "Connection lost. Check the result before retrying.";
        for state in self.view.requests.values_mut() {
            if state.loading {
                state.loading = false;
                state.error = Some(LOST.into());
            }
        }
        for key in View::slot_keys() {
            if let Some(slot) = self.view.slot_mut(key) {
                slot.lose(LOST);
            }
        }
        self.view.launch.catalog.loading = false;
        self.view.launch.catalog.error = Some("Hub disconnected. Reconnect to load models.".into());
        self.terminals_disconnected();
        self.view.conversation.loading = false;
        self.view.sessions.loading = false;
        self.view.shell.power_paused = power_paused;
        if power_paused {
            self.view.shell.power_pause_generation = self.epoch;
        }
        self.view.shell.notice = if power_paused {
            if self.view.shell.can_resume_power_pause {
                "Server requested a reconnect pause. Reconnect when you want to inspect or wake it."
                    .into()
            } else {
                "Local hub connection is paused. Restart it through its owning host when ready."
                    .into()
            }
        } else if self.view.shell.can_resume_power_pause {
            format!("{reason}. Reconnecting…")
        } else {
            reason
        };
        self.push_ready = false;
    }

    async fn event(&mut self, event: Event) {
        match event {
            Event::Connected => {
                self.epoch += 1;
                // Only this hub's own seed (fetched below) names the aliases.
                crate::launch::model_catalog::forget_alias_guesses();
                self.connected_at = Instant::now();
                self.first_replies.clear();
                self.archive_resync = true;
                self.open_resync = true;
                self.unseen_resync = true;
                self.view.shell.connected = true;
                self.view.shell.methods = self.backend.methods().map(Arc::new);
                self.view.shell.power_paused = false;
                self.view.shell.notice.clear();
                self.fleet_pending = false;
                self.conversation_pending = false;
                self.usage_pending = false;
                self.installed_pending = false;
                self.fetch_fleet();
                self.fetch_usage(false);
                self.fetch_installed();
                self.fetch_model_seed();
                // Re-read the shared archive on every connect: changes made by
                // another client while this one was away have no replay.
                self.request(crate::features::Request::Archive);
                // The same for the shared open set, which says what is Paused.
                self.request(crate::features::Request::OpenSessions);
                // And the finished-turn marks another client may have cleared.
                self.request(crate::features::Request::Unseen);
                // Where a launch could run: the New Agent host picker shows
                // only when this hub answers (older hubs have no queue).
                self.request(crate::features::Request::QueueTargets {
                    provider: None,
                    cwd: None,
                });
                if self.hosts_watch {
                    self.request(crate::features::Request::Hosts);
                    self.request(crate::features::Request::ProjectLinks);
                }
                let child = self.view.sessions.child.clone();
                self.select(self.view.sessions.selected.clone()).await;
                if child.is_some() {
                    self.view_child(child).await;
                }
                self.reopen_terminals().await;
            }
            Event::Disconnected(reason) => self.disconnected(reason, false),
            Event::PowerPaused => self.disconnected(String::new(), true),
            Event::Data { topic, data, hub } => {
                // Host and queue events, this hub's and forwarded peers', only
                // feed the Hosts view; they own nothing locally.
                if topic.starts_with("host.") || topic.starts_with("queue.") {
                    if self.hosts_watch
                        && self
                            .view
                            .topology
                            .hosts_live
                            .apply(&topic, hub.as_deref(), &data)
                    {
                        self.dirty = true;
                    }
                    return;
                }
                // Saved project links changed on this hub (a forwarded peer's
                // links are about its own projects): re-read the matrix.
                if topic == events::PROJECTS_LINKS_CHANGED {
                    if self.hosts_watch && hub.as_deref().is_none_or(str::is_empty) {
                        self.request(crate::features::Request::ProjectLinks);
                    }
                    return;
                }
                // This first client operates on the connected hub only. Never
                // interpret a federated session as locally owned.
                if hub.is_some()
                    || data
                        .get("hub")
                        .and_then(Value::as_str)
                        .is_some_and(|h| !h.is_empty())
                {
                    return;
                }
                if let Some(shell) = topic.strip_prefix(events::PTY_BYTES_PREFIX) {
                    // Output reaches the window through the feed's own wake.
                    self.terminal_bytes(shell, &data).await;
                    return;
                }
                if topic == events::AGENT_SNAPSHOT {
                    // Snapshots repeat what is already held; only a change
                    // republishes (upsert marks the fleet).
                    self.upsert(&data);
                    self.overlay_snapshot(&data);
                    return;
                }
                if topic == events::PTY_EXIT || topic == events::PTY_DESYNC {
                    if let Some(shell) = data["sessionId"].as_str() {
                        self.terminal_signal(shell, topic == events::PTY_EXIT).await;
                    }
                } else if crate::shell::ui_requests::TOPICS.contains(&topic.as_str()) {
                    self.queue_ui_request(&topic, &data);
                } else if topic == events::SESSION_ARCHIVE_CHANGED {
                    self.apply_archive(&data);
                } else if topic == events::PROJECT_GROUPS_CHANGED {
                    if self.view.status("project-groups").is_some() {
                        self.request(crate::features::Request::ProjectGroups);
                    }
                } else if topic == events::SESSION_OPEN_CHANGED {
                    self.apply_open(&data);
                } else if topic == events::SESSION_SEEN_CHANGED {
                    self.apply_unseen(&data);
                } else if self.view.sessions.child.is_none()
                    && self.view.sessions.selected.as_ref().is_some_and(|id| {
                        topic == format!("{}{id}", events::AGENT_CONVERSATION_PREFIX)
                    })
                {
                    self.conversation_event(data);
                }
            }
        }
        self.dirty = true;
    }

    /// A UI request from the bus, queued for the window, or a warning when
    /// it cannot be.
    fn queue_ui_request(&mut self, topic: &str, data: &Value) {
        match crate::shell::ui_requests::parse(topic, data) {
            Ok(Some((intent, payload)))
                if self.view.shell.ui_requests.len() < crate::shell::ui_requests::MAX_PENDING =>
            {
                self.action_number += 1;
                self.view
                    .shell
                    .ui_requests
                    .push(crate::shell::ui_requests::Request {
                        number: self.action_number,
                        intent,
                        payload,
                    });
            }
            Ok(Some(_)) => {
                self.view.shell.ui_request_warning =
                    "UI request queue is full; the new request was not applied.".into()
            }
            Err(error) => self.view.shell.ui_request_warning = error.to_string(),
            Ok(None) => (),
        }
    }

    /// Folds a snapshot event into the fleet read in flight, so its reply
    /// cannot roll this newer state back.
    fn overlay_snapshot(&mut self, data: &Value) {
        if self.fleet_pending
            && let Some(id) = crate::wire::dto::session_id(data)
            && self.fleet_overlay.len() < MAX_SESSIONS
        {
            // Store the projection rather than retaining rich transcripts.
            let mut merged = self.fleet_overlay.remove(id).unwrap_or(json!({}));
            for key in [
                "sessionId",
                "session_id",
                "label",
                "customName",
                "cwd",
                "mode",
                "ambientState",
                "starting",
                "status",
                "transport",
                "provider",
                "parentSessionId",
                "parent_session_id",
                "model",
                "requestedSelection",
                "settings",
                "pending",
                "pendingApproval",
                "pendingQuestions",
            ] {
                if let Some(v) = data.get(key) {
                    merged[key] = v.clone();
                }
            }
            // Child membership and status too, or a fleet read
            // served before this event rolls finished children
            // back to running (or drops new ones) until the next
            // event. Kept as the bounded projection.
            if let Some(session) = self.sessions.get(id) {
                // Clear uses completed tool calls as work evidence.
                // Carry the parsed scalar, not an arbitrary payload,
                // and cover aliases a stale read may have supplied.
                if ["toolCalls", "totalToolCalls", "tool_calls"]
                    .iter()
                    .any(|key| data.get(*key).is_some())
                {
                    for key in ["toolCalls", "totalToolCalls", "tool_calls"] {
                        merged[key] = json!(session.telemetry.tool_calls);
                    }
                }
                for (key, value) in [
                    ("subagents", &session.subagents),
                    ("workflows", &session.workflows),
                ] {
                    if data.get(key).is_some() {
                        merged[key] = Value::clone(value);
                    }
                }
            }
            self.fleet_overlay.insert(id.into(), merged);
        }
    }

    /// A conversation delta for the selected session: applied, buffered
    /// behind a read in flight, or answered with a fresh read.
    fn conversation_event(&mut self, data: Value) {
        // Sized only while a read is in flight: that backlog is all it bounds.
        let size = if self.conversation_pending {
            data.to_string().len()
        } else {
            0
        };
        if let Ok(delta) = serde_json::from_value::<Delta>(data) {
            if delta.ready {
                self.push_ready = true;
                // A subscribe ack alone does not establish the
                // provider's demand/SSE path. Reseed after ready so
                // updates between the first read and readiness are
                // observed even when there is no subsequent delta.
                if self.conversation_pending {
                    self.resync_after_read = true;
                } else {
                    self.fetch_conversation();
                }
            } else if self.conversation_pending {
                if delta.reset {
                    self.buffered.clear();
                    self.resync_after_read = true;
                    self.reset_pending = true;
                } else if !self.reset_pending {
                    // Keep a streaming reply moving while the read is in
                    // flight. The read's snapshot replaces this, then the
                    // held deltas are folded onto it again.
                    if !self.view.conversation.loading {
                        let streaming = self.streaming();
                        self.view
                            .conversation
                            .transcript
                            .delta(delta.clone(), streaming);
                    }
                    if !self.resync_after_read {
                        self.buffered_bytes += size;
                        // Contiguous token chunks fold into one held delta,
                        // so only a 2 MiB backlog or a run of unrelated
                        // deltas forces a re-read.
                        if crate::conversation::transcript::buffer_delta(&mut self.buffered, delta)
                            > 64
                            || self.buffered_bytes > 2 * 1024 * 1024
                        {
                            self.buffered.clear();
                            self.resync_after_read = true;
                        }
                    }
                }
            } else {
                self.push_ready = true;
                // RPC completions and events use different queues.
                // Even a reset received before a reply on the wire
                // may be processed after it here. Always read after
                // resets, including when no read appears pending.
                if delta.reset {
                    self.view.conversation.loading = true;
                    self.fetch_conversation();
                } else if self
                    .view
                    .conversation
                    .transcript
                    .delta(delta, self.streaming())
                    == Fold::Gap
                {
                    self.fetch_conversation();
                }
            }
        }
    }

    fn streaming(&self) -> bool {
        self.view
            .sessions
            .selected
            .as_ref()
            .and_then(|id| self.sessions.get(id))
            .is_some_and(|s| s.transport.is_stream())
    }

    fn act(&mut self, session: SessionId, action: Action) {
        if self.view.shell.busy {
            return;
        }
        self.action_number += 1;
        let number = self.action_number;
        let valid = self.view.shell.connected
            && self.view.sessions.selected.as_ref() == Some(&session)
            && self.view.may_call(action.method())
            && self.sessions.get(&session).is_some_and(|s| {
                (!s.stopped()
                    || matches!(&action, Action::Queue(op) if !op.needs_live_session())
                    || matches!(&action, Action::Rename(_)))
                    && match &action {
                        Action::Approve(..) => s.approval.is_some(),
                        Action::DenyWithNote(note, _) => {
                            s.approval.is_some() && !note.trim().is_empty() && note.len() <= 4000
                        }
                        // Only an option the card on screen offered, on that card.
                        Action::AlwaysAllow { option, .. } => {
                            s.approval.as_ref().is_some_and(|a| {
                                crate::sessions::session_controls::always_options(a)
                                    .iter()
                                    .any(|o| &o.id == option)
                            })
                        }
                        Action::Compact(instructions) => instructions.len() <= 4000,
                        Action::Revert(uuid) => {
                            s.provider == Provider::Codex
                                && crate::sessions::session_controls::usable_uuid(uuid)
                        }
                        Action::SetPlanMode { posture, .. } => {
                            s.plan_mode_available() && matches!(posture.as_str(), "ask" | "yolo")
                        }
                        Action::Review(target) => {
                            s.provider == Provider::Codex && target.wire().is_ok()
                        }
                        Action::Goal(change) => s.provider == Provider::Codex && change.valid(),
                        Action::SandboxSetup => s.windows_sandbox.is_some(),
                        Action::Rename(name) => {
                            !name.trim().is_empty()
                                && name.trim().len() <= 200
                                && !name.chars().any(char::is_control)
                        }
                        Action::McpStatus => true,
                        Action::McpReconnect(server) => {
                            !server.is_empty()
                                && s.status
                                    .mcp_servers
                                    .iter()
                                    .flatten()
                                    .any(|m| &m.name == server)
                        }
                        Action::SetFastMode(_) => s.status.fast_mode.is_some(),
                        Action::Answer(text, _) => {
                            s.questions.is_some() && !text.trim().is_empty() && text.len() <= 65536
                        }
                        Action::Send(text) | Action::SendNow(text) => {
                            !self.view.conversation.loading
                                && !text.trim().is_empty()
                                && text.len() <= 65536
                        }
                        Action::SendImages { text, images, .. } => {
                            !self.view.conversation.loading
                                && !text.trim().is_empty()
                                && text.len() <= 65536
                                && !images.is_empty()
                                && images.len() <= crate::features::MAX_IMAGES
                                && s.takes_images()
                        }
                        Action::Queue(op) => op.text().is_none_or(|text| {
                            !text.trim().is_empty()
                                && text.len() <= crate::sessions::message_queue::MAX_TEXT_BYTES
                        }),
                        Action::Stop | Action::Terminate => true,
                        Action::Answers(answers, _) => {
                            // An MCP form's optional fields may be blank; its
                            // consent (the last answer) never is.
                            let blank_ok = s.elicitation_server.is_some();
                            s.questions.is_some()
                                && !answers.is_empty()
                                && answers.len() <= 20
                                && answers.last().is_some_and(|a| !a.trim().is_empty())
                                && answers
                                    .iter()
                                    .all(|a| (blank_ok || !a.trim().is_empty()) && a.len() <= 65536)
                        }
                        Action::SetModel { model, effort, .. } => {
                            !model.trim().is_empty()
                                && model.len() < 256
                                && effort.as_deref().is_none_or(crate::launch::valid_effort)
                        }
                        Action::SetEffort(effort) => crate::launch::valid_effort(effort),
                        Action::SetPermission { mode, .. } => {
                            Permission::from_wire(&s.provider, mode).is_some()
                        }
                    }
            });
        if !valid {
            self.view.sessions.receipt = Some(ActionReceipt {
                number,
                session,
                action,
                error: Some(
                    "Action unavailable for this session or connection; nothing was sent".into(),
                ),
            });
        } else {
            if let Some(text) = action.sent_text() {
                if self.view.sessions.pending_messages.len() >= 32 {
                    self.view.sessions.receipt = Some(ActionReceipt { number, session, action, error: Some("Too many unacknowledged messages; wait for delivery before sending more".into()) });
                    self.dirty = true;
                    return;
                }
                let rows = &self.view.conversation.transcript.rows;
                let before = rows
                    .iter()
                    .rposition(|r| r.role == "You")
                    .and_then(|ix| crate::conversation::reading::Anchor::at(rows, ix));
                let steered = self.sessions.get(&session).is_some_and(Session::busy)
                    || self
                        .view
                        .sessions
                        .pending_messages
                        .iter()
                        .any(|p| p.session == session);
                self.view.sessions.pending_messages.push(PendingMessage {
                    number,
                    session: session.clone(),
                    text: text.to_owned(),
                    steered,
                    now: matches!(
                        action,
                        Action::SendNow(_) | Action::SendImages { now: true, .. }
                    ),
                    queued: false,
                    accepted: false,
                    uuid: None,
                    before,
                });
            }
            self.view.shell.busy = true;
            let backend = self.backend.clone();
            let stream = self
                .sessions
                .get(&session)
                .is_some_and(|s| s.transport.is_stream());
            self.push_in_flight(Box::pin(async move {
                let result = backend.action(session.as_str(), &action, stream).await;
                Completion::Action(number, session, action, result)
            }));
        }
        self.dirty = true;
    }

    fn create(&mut self, request: NewSession) {
        if self.view.launch.creating {
            return;
        }
        self.action_number += 1;
        let number = self.action_number;
        let params = request.params().and_then(|params| {
            anyhow::ensure!(
                self.view.shell.connected,
                "Hub disconnected; session was not created"
            );
            anyhow::ensure!(
                self.view.launch.handoff.is_none(),
                "A handoff is preparing a new session; start this one when it finishes"
            );
            Ok(params)
        });
        match params {
            Err(error) => {
                self.view.launch.spawn_receipt = Some(SpawnReceipt {
                    number,
                    session: None,
                    error: Some(error.to_string()),
                    unsent_message: None,
                });
            }
            Ok(params) => {
                self.view.launch.creating = true;
                let backend = self.backend.clone();
                self.push_in_flight(Box::pin(async move {
                    let result = backend.spawn(params).await;
                    Completion::Spawn(number, request, None, result)
                }));
            }
        }
        self.dirty = true;
    }

    /// Start a handoff: the brief first, then (in `complete`) the successor.
    /// One at a time and never beside a launch, so a repeated click or a
    /// second window cannot start a second successor.
    fn handoff(&mut self, request: crate::launch::handoff::Request) {
        self.action_number += 1;
        let number = self.action_number;
        // Refused with a receipt rather than dropped, so the asking window
        // never waits on a handoff that will not happen. The running one
        // keeps its progress (`finish_handoff` matches by number).
        let checked = if self.view.launch.handoff.is_some() || self.view.launch.creating {
            Err(anyhow!(
                "Another handoff or launch is already in progress; nothing new was started"
            ))
        } else if !self.view.shell.connected {
            Err(anyhow!("Hub disconnected; nothing was started"))
        } else {
            match self.sessions.get(&request.source) {
                Some(source) => request.validate(source),
                None => Err(anyhow!(
                    "The session is no longer listed; nothing was started"
                )),
            }
        };
        if let Err(error) = checked {
            self.finish_handoff(
                number,
                (&request.source, &request.successor.provider),
                None,
                None,
                Some(error.to_string()),
            );
            return;
        }
        self.view.launch.handoff = Some(crate::launch::handoff::Progress {
            number,
            source: request.source.clone(),
            provider: request.successor.provider.clone(),
            stage: crate::launch::handoff::Stage::Brief(request.brief),
        });
        let backend = self.backend.clone();
        self.push_in_flight(Box::pin(async move {
            let result = backend
                .handoff_brief(request.source.as_str(), request.brief)
                .await;
            Completion::HandoffBrief(number, request, result)
        }));
        self.dirty = true;
    }

    fn finish_handoff(
        &mut self,
        number: u64,
        (source, provider): (&SessionId, &Provider),
        successor: Option<SessionId>,
        brief: Option<crate::launch::handoff::Written>,
        error: Option<String>,
    ) {
        if self
            .view
            .launch
            .handoff
            .as_ref()
            .is_some_and(|p| p.number == number)
        {
            self.view.launch.handoff = None;
        }
        let receipt = crate::launch::handoff::HandoffReceipt {
            number,
            source: source.clone(),
            provider: provider.clone(),
            successor,
            brief,
            error,
        };
        self.view.shell.notice = receipt.summary();
        self.view.launch.handoff_receipt = Some(receipt);
        self.dirty = true;
    }

    async fn complete(&mut self, completion: Completion) {
        match completion {
            Completion::Request(epoch, number, request, result) => {
                let key = request.key();
                if epoch != self.epoch
                    || (!matches!(key, "project-touch" | "archive-set")
                        && self.view.status(key).is_none_or(|s| s.number != number))
                {
                    return;
                }
                let (value, error) = match result {
                    Ok(v) => (v, None),
                    Err(e) => (Value::Null, Some(e.to_string())),
                };
                let value = Arc::new(value);
                if matches!(key, "projects" | "project-save" | "project-touch") && error.is_none() {
                    self.view
                        .workspace
                        .adopt_registry(crate::wire::dto::workspace::registry(&value));
                }
                if matches!(key, "archive" | "archive-set") && error.is_none() {
                    self.apply_archive(&value);
                }
                // A snooze answers the open document, an undo the archive:
                // adopt them now rather than waiting for their change events.
                if matches!(key, "session-open" | "session-snooze") && error.is_none() {
                    self.apply_open(&value);
                }
                if matches!(key, "session-unseen" | "session-seen") && error.is_none() {
                    self.apply_unseen(&value);
                }
                if key == "session-undo" && error.is_none() {
                    self.apply_archive(&value);
                }
                // A fresh Hosts snapshot already shows what events reported.
                if matches!(key, "hosts" | "host-action") && error.is_none() {
                    let snapshot = crate::topology::hosts::Snapshot::parse(&value);
                    self.view.topology.hosts_live.settle(&snapshot);
                }
                // A saved or removed link changes what the matrix resolves.
                if key == "link-action" && error.is_none() && self.hosts_watch {
                    self.request(crate::features::Request::ProjectLinks);
                }
                // An older page joins the list it was asked for; one asked
                // for a list since replaced (a refresh) is dropped.
                if let crate::features::Request::HistoryPage {
                    cursor: Some(cursor),
                    ..
                } = &request
                    && error.is_none()
                {
                    self.append_history(cursor, &value);
                }
                if let crate::features::Request::ForgetSession { session } = &request
                    && error.is_none()
                {
                    self.forget_history_row(session);
                }
                // A fork opens as soon as the hub has made it.
                if let crate::features::Request::Fork { session, label, .. } = &request
                    && error.is_none()
                    && let Some(id) = value["sessionId"].as_str().map(SessionId::from)
                {
                    let source = self
                        .sessions
                        .get(session.as_str())
                        .cloned()
                        .unwrap_or_default();
                    let row = json!({"sessionId":id,"cwd":source.cwd,"provider":source.provider,
                        "transport":"stream","mode":"unknown","model":source.model,
                        "label":label.clone().unwrap_or_default(),
                        "parentSessionId":source.parent_session_id});
                    if !self.sessions.contains_key(&id) {
                        self.upsert(&row);
                        self.fleet_dirty = true;
                    }
                    // Like a spawn: a fleet read served before the hub lists
                    // the fork must not drop it.
                    self.created_row = Some(row);
                    self.view.shell.notice = format!("Forked from {}", source.title());
                    self.select(Some(id)).await;
                    self.fetch_fleet();
                }
                if let crate::features::Request::SetArchive { session, archived } = &request {
                    self.view
                        .sessions
                        .archive_receipts
                        .push_back(ArchiveReceipt {
                            number,
                            session: session.clone(),
                            archived: *archived,
                            error: error.clone(),
                        });
                    if self.view.sessions.archive_receipts.len() > 128 {
                        self.view.sessions.archive_receipts.pop_front();
                    }
                }
                if let crate::features::Request::TouchProject { path, at } = &request {
                    self.view
                        .workspace
                        .touch_receipts
                        .push_back(ProjectTouchReceipt {
                            number,
                            path: path.clone(),
                            at: *at,
                            error: error.clone(),
                        });
                    if self.view.workspace.touch_receipts.len() > 128 {
                        self.view.workspace.touch_receipts.pop_front();
                    }
                }
                match self.view.slot_mut(key) {
                    Some(slot) => slot.finish(number, request, &value, error),
                    None => {
                        self.view.requests.insert(
                            key,
                            crate::features::RequestState {
                                number,
                                request,
                                loading: false,
                                value,
                                error,
                            },
                        );
                    }
                }
            }
            Completion::Models(epoch, number, result) => {
                if epoch != self.epoch || number != self.catalog_number {
                    return;
                }
                self.view.launch.catalog.loading = false;
                match result {
                    Ok(models) if !models.is_empty() => {
                        self.view.launch.catalog.models = models;
                        self.view.launch.catalog.error = None;
                        self.catalogs.insert(
                            self.view.launch.catalog.key.provider.clone(),
                            self.view.launch.catalog.clone(),
                        );
                    }
                    Ok(_) => self.view.launch.catalog.error = Some("No models returned. Use the provider default, enter a custom model, or retry.".into()),
                    Err(error) => self.view.launch.catalog.error = Some(format!("Could not load models: {error}")),
                }
            }
            // Only the hub still connected seeds the alias versions; a late
            // answer from one this client has left is dropped. Publishing
            // renames what the view caches. The list itself is the New Agent
            // menu's to load.
            Completion::ModelSeed(epoch, result) => {
                if epoch == self.epoch
                    && let Ok(guesses) = result
                {
                    crate::launch::apply_alias_guesses(&guesses);
                    self.dirty = true;
                }
            }
            Completion::HandoffBrief(number, request, result) => {
                if self
                    .view
                    .launch
                    .handoff
                    .as_ref()
                    .is_none_or(|p| p.number != number)
                {
                    return;
                }
                let brief = match result
                    .and_then(|reply| crate::launch::handoff::written(&reply, request.brief))
                {
                    Ok(brief) => brief,
                    Err(error) => {
                        self.finish_handoff(
                            number,
                            (&request.source, &request.successor.provider),
                            None,
                            None,
                            Some(error.to_string()),
                        );
                        return;
                    }
                };
                // Launch checks again: the connection may have dropped while
                // the source agent was writing.
                let params = request.successor.params().and_then(|params| {
                    anyhow::ensure!(self.view.shell.connected, "the hub disconnected");
                    anyhow::ensure!(!self.view.launch.creating, "another launch is in progress");
                    Ok(params)
                });
                match params {
                    Err(error) => {
                        self.finish_handoff(
                            number,
                            (&request.source, &request.successor.provider),
                            None,
                            Some(brief),
                            Some(error.to_string()),
                        );
                    }
                    Ok(params) => {
                        if let Some(progress) = &mut self.view.launch.handoff {
                            progress.stage = crate::launch::handoff::Stage::Starting;
                        }
                        self.view.launch.creating = true;
                        let backend = self.backend.clone();
                        let spawn = HandoffSpawn {
                            source: request.source.clone(),
                            brief,
                        };
                        self.push_in_flight(Box::pin(async move {
                            let result = backend.spawn(params).await;
                            Completion::Spawn(number, request.successor, Some(spawn), result)
                        }));
                    }
                }
            }
            Completion::Spawn(number, request, handoff, result) => {
                self.view.launch.creating = false;
                let result = result.and_then(|value| {
                    anyhow::ensure!(value["sessionId"].as_str().is_some_and(|id| !id.is_empty()),
                        "Spawn returned no session ID; outcome unknown. Refresh sessions before retrying");
                    Ok(value)
                });
                match result {
                    Ok(value) => {
                        let id = SessionId::from(value["sessionId"].as_str().unwrap());
                        // A handoff's takeover message is staged for review,
                        // never sent on the user's behalf.
                        let unsent_message = match &handoff {
                            Some(handoff) => Some(crate::launch::handoff::successor_prompt(
                                &handoff.brief.path,
                            )),
                            None => (!request.message.trim().is_empty()
                                && value["messageQueued"] != true)
                                .then(|| request.message.clone()),
                        };
                        let row = json!({"sessionId":id,"cwd":request.cwd.trim(),"label":request.label.trim(),"transport":"stream","mode":"unknown","provider":request.provider,"model":request.model});
                        // Preserve the acknowledged identity across an older fleet read.
                        if !self.sessions.contains_key(&id) {
                            self.upsert(&row);
                        } else if self.sessions.get(&id).is_some_and(Session::stopped) {
                            // A resume of the same id: the held row still
                            // says it ended. The hub accepted the restart, so
                            // it reads Starting until the next snapshot.
                            self.upsert(&json!({"sessionId":id,"mode":"unknown","starting":true}));
                        }
                        self.created_row = Some(row);
                        self.select(Some(id.clone())).await;
                        self.view.shell.notice = if unsent_message.is_some() {
                            "Session created. Initial message delivery was not confirmed; check the conversation before sending the retained draft.".into()
                        } else {
                            "Session created".into()
                        };
                        self.view.launch.spawn_receipt = Some(SpawnReceipt {
                            number,
                            session: Some(id.clone()),
                            error: None,
                            unsent_message,
                        });
                        if let Some(handoff) = handoff {
                            self.finish_handoff(
                                number,
                                (&handoff.source, &request.provider),
                                Some(id),
                                Some(handoff.brief),
                                None,
                            );
                        }
                        self.fetch_fleet();
                    }
                    // A failed handoff launch is the handoff's to report; the
                    // New Agent form never shows another flow's error.
                    Err(error) => match handoff {
                        Some(handoff) => self.finish_handoff(
                            number,
                            (&handoff.source, &request.provider),
                            None,
                            Some(handoff.brief),
                            Some(error.to_string()),
                        ),
                        None => {
                            self.view.launch.spawn_receipt = Some(SpawnReceipt {
                                number,
                                session: None,
                                error: Some(error.to_string()),
                                unsent_message: None,
                            });
                        }
                    },
                }
            }
            Completion::Child(epoch, selection, result)
                if epoch == self.epoch && selection == self.selection =>
            {
                self.child_pending = false;
                let was_loading = std::mem::replace(&mut self.view.conversation.loading, false);
                let Some(target) = self.view.sessions.child.clone() else {
                    return;
                };
                let snapshot = result.and_then(|value| {
                    anyhow::ensure!(!value.is_null(), "Subagent transcript is not available yet");
                    anyhow::ensure!(
                        value["session_id"]
                            .as_str()
                            .is_none_or(|id| id == target.parent)
                            && value["agent_id"]
                                .as_str()
                                .is_none_or(|id| id == target.agent),
                        "Subagent transcript belongs to another session"
                    );
                    Ok(serde_json::from_value::<ConversationSnapshot>(value)?)
                });
                match snapshot {
                    Ok(snapshot) => {
                        let seen = Some((snapshot.seq, snapshot.items.len()));
                        if seen == self.child_seen
                            && !was_loading
                            && !self
                                .view
                                .shell
                                .notice
                                .starts_with("Conversation unavailable:")
                        {
                            return;
                        }
                        self.child_seen = seen;
                        // Same fold and identity-stable keys as a parent reseed,
                        // so polling keeps the reader's place.
                        self.view
                            .conversation
                            .transcript
                            .snapshot_for_transport(snapshot, false);
                        if self
                            .view
                            .shell
                            .notice
                            .starts_with("Conversation unavailable:")
                        {
                            self.view.shell.notice.clear();
                        }
                    }
                    Err(e) => self.view.shell.notice = format!("Conversation unavailable: {e}"),
                }
                self.dirty = true;
            }
            Completion::Usage(epoch, result) if epoch == self.epoch => {
                self.usage_pending = false;
                self.log_first_reply("usage", self.last_usage);
                // Older hubs lack usage.report; a failed refresh keeps the last
                // reading, whose rolled-over windows drop out on their own.
                // The hub caches its report for a minute, so most polls
                // repeat the last one; only a change republishes.
                let (usage, usage_error) = match result {
                    Ok(report) => (Some(crate::wire::dto::usage::usage_report(&report)), None),
                    Err(error) => (
                        self.view.usage.report().cloned(),
                        Some(crate::conversation::presentation::head(
                            &error.to_string(),
                            200,
                        )),
                    ),
                };
                if self.view.usage.settle(usage, usage_error) {
                    self.dirty = true;
                }
            }
            Completion::Installed(epoch, result) if epoch == self.epoch => {
                self.installed_pending = false;
                // A failed check keeps the last answer; unknown never nags.
                if let Ok(Value::Array(rows)) = result {
                    self.view.launch.installed = rows
                        .iter()
                        .filter_map(|row| {
                            Some((
                                row["provider"].as_str()?.to_owned(),
                                row["found"].as_bool()?,
                            ))
                        })
                        .collect();
                    self.dirty = true;
                }
            }
            Completion::Fleet(epoch, result) if epoch == self.epoch => {
                self.fleet_pending = false;
                self.log_first_reply("fleet", self.last_fleet);
                self.view.sessions.loading = false;
                match result {
                    Ok(Value::Array(rows)) => {
                        if self.view.shell.notice.starts_with("Sessions unavailable:") {
                            self.view.shell.notice.clear();
                        }
                        // The open session stays whatever its state: a read
                        // that omits it (a launch the hub has not listed yet,
                        // a history row, a session aged out while watched)
                        // must not pull the conversation out from under you.
                        let retained = self
                            .view
                            .sessions
                            .selected
                            .as_ref()
                            .and_then(|id| self.sessions.get(id))
                            .cloned();
                        self.sessions.clear();
                        if let Some(s) = retained {
                            self.sessions.insert(s.id.clone(), s);
                        }
                        for row in rows.into_iter().take(MAX_SESSIONS) {
                            if row
                                .get("hub")
                                .and_then(Value::as_str)
                                .is_none_or(str::is_empty)
                            {
                                self.upsert(&row);
                            }
                        }
                        for (_, row) in std::mem::take(&mut self.fleet_overlay) {
                            self.upsert(&row);
                        }
                        if let Some(row) = self.created_row.take() {
                            let id = row["sessionId"].as_str().unwrap();
                            if !self.sessions.contains_key(id) {
                                self.upsert(&row);
                                self.created_row = Some(row);
                            }
                        }
                        self.fleet_dirty = true;
                        // Pick a first session only when none is open, or
                        // the selected id never had a row here. A held one
                        // was retained above, so this never moves away from it.
                        if self
                            .view
                            .sessions
                            .selected
                            .as_ref()
                            .is_none_or(|id| !self.sessions.contains_key(id))
                        {
                            self.select(self.sessions.keys().next().cloned()).await;
                        }
                    }
                    Ok(_) => {
                        self.view.shell.notice =
                            "Sessions unavailable: hub returned an invalid session list".into()
                    }
                    Err(e) => self.view.shell.notice = format!("Sessions unavailable: {e}"),
                }
            }
            Completion::Older(epoch, selection, before, result)
                if epoch == self.epoch && selection == self.selection =>
            {
                self.older_read = None;
                self.dirty = true;
                // A full read began meanwhile: it owns the transcript, and
                // clears `loading_older` itself when it lands.
                if self.conversation_pending {
                    return;
                }
                self.view.conversation.loading_older = false;
                let Ok(value) = result else {
                    return;
                };
                if value["before"].as_u64() != Some(before) {
                    // No echo: this hub ignored the cursor and sent its
                    // newest page. Page the old way from here on.
                    self.cursor_paging = false;
                    self.conversation_limit += CONVERSATION_PAGE;
                    self.view.conversation.loading_older = true;
                    self.fetch_conversation();
                    return;
                }
                let window_first_seq = value["window_first_seq"].as_u64();
                if let Ok(page) = serde_json::from_value::<ConversationSnapshot>(value) {
                    let streaming = self.streaming();
                    if self.view.conversation.transcript.prepend_page(
                        page,
                        before,
                        window_first_seq,
                        streaming,
                    ) {
                        // Reconciling reads re-read the window by size.
                        self.conversation_limit += CONVERSATION_PAGE;
                    }
                }
            }
            Completion::Conversation(epoch, selection, result)
                if epoch == self.epoch && selection == self.selection =>
            {
                self.conversation_pending = false;
                self.log_first_reply("conversation", self.last_conversation);
                self.view.conversation.loading = false;
                self.view.conversation.loading_older = false;
                let window_first_seq = result
                    .as_ref()
                    .ok()
                    .and_then(|v| v["window_first_seq"].as_u64());
                match result.and_then(|v| {
                    serde_json::from_value::<ConversationSnapshot>(v).map_err(Into::into)
                }) {
                    Ok(snapshot) => {
                        // Sequence counters restart on reset. A buffered reset
                        // and an in-flight snapshot cannot be ordered by seq:
                        // either may describe the old generation. Read again
                        // after observing the reset rather than overwrite newer
                        // state with the reset's earlier retained window.
                        if self.resync_after_read {
                            // Only a reset hides the live transcript; an
                            // overflowed buffer re-reads behind the stream.
                            self.view.conversation.loading |= self.reset_pending;
                            self.fetch_conversation();
                            self.dirty = true;
                            return;
                        }
                        let streaming = self.streaming();
                        self.view.conversation.transcript.snapshot_page(
                            snapshot,
                            window_first_seq,
                            streaming,
                        );
                        if self
                            .view
                            .shell
                            .notice
                            .starts_with("Conversation unavailable:")
                        {
                            self.view.shell.notice.clear();
                        }
                        let mut gap = false;
                        for delta in self.buffered.drain(..) {
                            if self.view.conversation.transcript.delta(delta, streaming)
                                == Fold::Gap
                            {
                                gap = true;
                                break;
                            }
                        }
                        if gap {
                            self.fetch_conversation();
                        }
                    }
                    Err(e) => {
                        self.push_ready = false;
                        self.view.shell.notice = format!("Conversation unavailable: {e}");
                    }
                }
            }
            Completion::Terminal(epoch, agent, generation, step) => {
                // One of these settles per key typed, per resize and per
                // keepalive. They change the view only through
                // `set_terminal`, which marks it; republishing for each
                // would rebuild the whole window on every keystroke.
                let routine = matches!(
                    step,
                    ShellStep::Input(Ok(_)) | ShellStep::Resized | ShellStep::Keepalive(_)
                );
                if epoch == self.epoch {
                    self.terminal_done(agent, generation, step).await;
                }
                if routine {
                    return;
                }
            }
            Completion::Action(number, session, action, result) => {
                self.view.shell.busy = false;
                let queued = result
                    .as_ref()
                    .is_ok_and(|v| v["queued"] == true || v["disposition"] == "queued");
                // After Stop: which of the user's messages still run.
                let interrupt = match (&action, &result) {
                    (Action::Stop, Ok(reply)) => crate::sessions::provider_status::Interrupt::parse(reply)
                        .map(|interrupt| {
                            interrupt.notice(|uuid| {
                                self.view
                                    .conversation.transcript
                                    .rows
                                    .iter()
                                    .rev()
                                    .find(|r| r.role == "You" && r.uuid == uuid)
                                    .map(|r| r.text.clone())
                                    .or_else(|| {
                                        self.view
                                            .sessions.pending_messages
                                            .iter()
                                            .find(|p| p.uuid.as_deref() == Some(uuid))
                                            .map(|p| p.text.clone())
                                    })
                            })
                        })
                        .or_else(|| {
                            reply["interruptError"].as_str().map(|e| {
                                format!(
                                    "Stopped. The agent did not say which of your messages still run: {}",
                                    crate::conversation::presentation::head(e, 300)
                                )
                            })
                        }),
                    _ => None,
                };
                // The uuid stamped on a delivered send, so its receipts and an
                // interrupt's report can name it.
                let message_uuid = result
                    .as_ref()
                    .ok()
                    .and_then(|v| v["messageUuid"].as_str())
                    .filter(|u| crate::sessions::session_controls::usable_uuid(u))
                    .map(str::to_owned);
                // The hub could only hand the images over as file paths
                // (held for later, or a session without image input).
                let as_markers = result.as_ref().is_ok_and(|v| v["imagesAsMarkers"] == true);
                let error = result
                    .and_then(|v| {
                        anyhow::ensure!(
                            v["ok"] != false,
                            "{}",
                            v["error"].as_str().unwrap_or("Request refused")
                        );
                        Ok(v)
                    })
                    .err()
                    .map(|e| e.to_string());
                if error.is_some() {
                    self.view
                        .sessions
                        .pending_messages
                        .retain(|p| p.number != number);
                } else if let Some(pending) = self
                    .view
                    .sessions
                    .pending_messages
                    .iter_mut()
                    .find(|p| p.number == number)
                {
                    pending.accepted = true;
                    pending.queued |= queued && !pending.now;
                    pending.uuid = message_uuid;
                }
                // A refused live switch says what was refused: the title chip
                // keeps the hub's recorded value, so the notice is the only
                // sign the pick did not take.
                let error = error.map(|error| match &action {
                    _ if error.starts_with("The model change was accepted") => error,
                    // The card moved on: never retried; the refreshed row
                    // below shows the current one.
                    _ if action.card().is_some()
                        && crate::sessions::session_controls::stale_card(&error) =>
                    {
                        crate::sessions::session_controls::STALE_NOTICE.into()
                    }
                    Action::SetPlanMode { .. } => format!("Plan mode change refused: {error}"),
                    Action::Compact(_) => format!("Compaction refused: {error}"),
                    Action::Revert(_) => format!("Undo refused: {error}"),
                    Action::Review(_) => format!("Review not started: {error}"),
                    Action::Goal(_) => format!("Goal change refused: {error}"),
                    Action::SandboxSetup => format!("Sandbox setup refused: {error}"),
                    Action::Rename(_) => {
                        format!("Name saved on this device; the hub did not rename it: {error}")
                    }
                    Action::McpReconnect(server) => {
                        format!("Reconnecting {server} failed: {error}")
                    }
                    Action::SetFastMode(_) => format!("Fast mode change refused: {error}"),
                    Action::SetModel { .. } => format!("Model change refused: {error}"),
                    Action::SetEffort(_) => format!("Effort change refused: {error}"),
                    Action::SetPermission { .. } => format!("Access change refused: {error}"),
                    Action::Queue(op) => op.failure(&error),
                    _ => error,
                });
                self.view.shell.notice = error.clone().unwrap_or_else(|| {
                    if queued && action.sent_text().is_none() {
                        "Change queued; the provider will apply it when ready".into()
                    } else {
                        match &action {
                            Action::SetModel { model, effort, .. } => {
                                let model = crate::launch::model_catalog::model_display_name(model);
                                match effort {
                                    Some(effort) => format!(
                                        "Model change accepted: {model} · {} effort",
                                        crate::launch::effort_label(effort)
                                    ),
                                    None => format!("Model change accepted: {model}"),
                                }
                            }
                            Action::SetEffort(effort) => format!(
                                "Effort change accepted: {}",
                                crate::launch::effort_label(effort)
                            ),
                            Action::SetPermission { label, .. } => {
                                format!("Access change accepted: {label}")
                            }
                            Action::Queue(op) => op.success().into(),
                            Action::Stop => interrupt.clone().unwrap_or_default(),
                            Action::AlwaysAllow { label, .. } => format!("Allowed · {label}"),
                            Action::Compact(_) => "Compacting context…".into(),
                            Action::Revert(_) => {
                                "Undone: the conversation now ends before that message".into()
                            }
                            Action::SetPlanMode { plan: true, .. } => "Plan mode on".into(),
                            Action::SetPlanMode { plan: false, .. } => "Plan mode off".into(),
                            Action::Review(target) => {
                                format!("Review started: {}", target.label())
                            }
                            Action::Goal(crate::sessions::codex_extras::GoalChange::Clear) => {
                                "Goal cleared".into()
                            }
                            Action::Goal(_) => "Goal saved".into(),
                            Action::SandboxSetup => "Setting up the Windows sandbox…".into(),
                            Action::McpReconnect(server) => format!("Reconnecting {server}…"),
                            Action::SendImages { .. } if as_markers => IMAGES_AS_MARKERS.into(),
                            _ => String::new(),
                        }
                    }
                });
                self.view.sessions.receipt = Some(ActionReceipt {
                    number,
                    session,
                    action,
                    error,
                });
                self.fetch_fleet();
                self.fetch_conversation();
            }
            _ => return, // result belongs to an older connection or selection
        }
        self.dirty = true;
    }
}

/// Agent shells: one hub-owned shell per agent, attached while shown.
impl ControllerLoop {
    fn is_shell(&self, id: &str) -> bool {
        self.retired_shells.contains(id)
            || self.shells.values().any(|s| s.id.as_deref() == Some(id))
    }

    fn session_list(&self) -> Arc<Vec<Session>> {
        Arc::new(
            self.sessions
                .values()
                .filter(|s| !self.is_shell(s.id.as_str()))
                .cloned()
                .collect(),
        )
    }

    /// Selected conversation, UI commands, and every shell being streamed.
    async fn subscribe(&mut self) {
        let mut topics = BTreeSet::from([
            events::AGENT_SNAPSHOT.into(),
            events::SESSION_ARCHIVE_CHANGED.into(),
            events::SESSION_OPEN_CHANGED.into(),
            events::SESSION_SEEN_CHANGED.into(),
        ]);
        topics.extend(
            crate::shell::ui_requests::TOPICS
                .iter()
                .map(|s| s.to_string()),
        );
        if self.groups_watch {
            topics.insert(events::PROJECT_GROUPS_CHANGED.into());
        }
        if self.hosts_watch {
            topics.insert("host.*".into());
            topics.insert("queue.*".into());
            topics.insert("projects.*".into());
        }
        if let Some(id) = &self.view.sessions.selected {
            topics.insert(format!("{}{id}", events::AGENT_CONVERSATION_PREFIX));
        }
        let mut streaming = false;
        for shell in self.shells.values().filter(|s| s.wanted) {
            if let Some(id) = &shell.id {
                topics.insert(format!("{}{id}", events::PTY_BYTES_PREFIX));
                streaming = true;
            }
        }
        if streaming {
            topics.insert(events::PTY_EXIT.into());
            topics.insert(events::PTY_DESYNC.into());
        }
        let _ = self.backend.topics(topics).await;
    }

    fn set_terminal(
        &mut self,
        agent: &str,
        f: impl FnOnce(&mut crate::sessions::terminal::Terminal),
    ) {
        let entry = self
            .view
            .sessions
            .terminals
            .entry(agent.into())
            .or_insert_with(|| crate::sessions::terminal::Terminal {
                agent: agent.to_owned(),
                ..Default::default()
            });
        f(entry);
        self.dirty = true;
    }

    fn forget_shell_row(&mut self, id: &str) {
        if self.sessions.remove(id).is_some() {
            self.fleet_dirty = true;
        }
    }

    async fn terminal(&mut self, command: crate::sessions::terminal::Command) {
        use crate::sessions::terminal::{Command as T, Status};
        match command {
            T::Adopt(known) => {
                for (agent, id) in known {
                    if self.shells.contains_key(&agent) || id.is_empty() {
                        continue;
                    }
                    self.shell_generation += 1;
                    self.forget_shell_row(&id);
                    self.shells.insert(
                        agent.clone(),
                        Shell {
                            id: Some(id.clone()),
                            cwd: String::new(),
                            wanted: false,
                            attached: false,
                            generation: self.shell_generation,
                            input: Vec::new(),
                            input_busy: false,
                            size: (
                                crate::sessions::terminal::DEFAULT_COLS,
                                crate::sessions::terminal::DEFAULT_ROWS,
                            ),
                            resize_pending: false,
                            resize_busy: false,
                            last_keepalive: Instant::now(),
                        },
                    );
                    self.set_terminal(&agent, |t| {
                        t.shell = Some(id);
                        t.status = Status::Detached;
                    });
                }
            }
            T::Open {
                agent,
                cwd,
                cols,
                rows,
            } => {
                let shell = self.shells.entry(agent.clone()).or_insert_with(|| Shell {
                    id: None,
                    cwd: cwd.clone(),
                    wanted: false,
                    attached: false,
                    generation: 0,
                    input: Vec::new(),
                    input_busy: false,
                    size: (cols, rows),
                    resize_pending: false,
                    resize_busy: false,
                    last_keepalive: Instant::now(),
                });
                shell.wanted = true;
                if shell.cwd.is_empty() {
                    shell.cwd = cwd;
                }
                if shell.size != (cols, rows) {
                    shell.size = (cols, rows);
                    shell.resize_pending = shell.id.is_some();
                }
                if !self.view.shell.connected {
                    self.set_terminal(&agent, |t| {
                        t.status = Status::Failed;
                        t.error = Some("Reconnect to the hub to open a terminal.".into());
                    });
                    return;
                }
                let shell = &self.shells[&agent];
                match (&shell.id, shell.attached) {
                    (Some(_), true) => {}
                    (Some(_), false) => self.attach_shell(&agent).await,
                    (None, _) => self.create_shell(&agent),
                }
                self.flush_resize(&agent);
            }
            T::Hide { agent } => {
                let Some(shell) = self.shells.get_mut(&agent) else {
                    return;
                };
                shell.wanted = false;
                let detach = shell.attached.then(|| shell.id.clone()).flatten();
                shell.attached = false;
                if let Some(id) = detach {
                    let backend = self.backend.clone();
                    // Fire and forget: the lease also lapses on its own.
                    tokio::spawn(async move {
                        let _ = backend
                            .call(methods::SESSIONS_DETACH_TERMINAL, json!({"sessionId":id}))
                            .await;
                    });
                    self.set_terminal(&agent, |t| {
                        if t.status == Status::Live || t.status == Status::Attaching {
                            t.status = Status::Detached;
                        }
                    });
                }
                self.subscribe().await;
            }
            T::Input { agent, bytes } => {
                let Some(shell) = self.shells.get_mut(&agent) else {
                    return;
                };
                if shell.input.len() + bytes.len() > MAX_TERMINAL_INPUT {
                    self.set_terminal(&agent, |t| {
                        t.error = Some(
                            "Input is arriving faster than the hub accepts it; some was not sent."
                                .into(),
                        );
                    });
                    return;
                }
                shell.input.extend_from_slice(&bytes);
                self.flush_input(&agent);
            }
            T::Resize { agent, cols, rows } => {
                let Some(shell) = self.shells.get_mut(&agent) else {
                    return;
                };
                if shell.size != (cols, rows) {
                    shell.size = (cols, rows);
                    shell.resize_pending = true;
                    self.flush_resize(&agent);
                }
            }
            T::Restart {
                agent,
                cwd,
                cols,
                rows,
            } => {
                if let Some(shell) = self.shells.get_mut(&agent) {
                    if let Some(id) = shell.id.take() {
                        self.view.sessions.terminal_feed.forget(&id);
                        self.retired_shells.insert(id.clone());
                        let backend = self.backend.clone();
                        tokio::spawn(async move {
                            let _ = backend
                                .call(
                                    methods::CLAUDE_SIGNAL,
                                    json!({"sessionId":id,"signal":"SIGKILL"}),
                                )
                                .await;
                        });
                    }
                    shell.cwd = cwd;
                    shell.size = (cols, rows);
                    shell.wanted = true;
                    shell.attached = false;
                    shell.input.clear();
                } else {
                    return Box::pin(self.terminal(T::Open {
                        agent,
                        cwd,
                        cols,
                        rows,
                    }))
                    .await;
                }
                if self.view.shell.connected {
                    self.create_shell(&agent);
                }
                self.subscribe().await;
            }
        }
    }

    fn create_shell(&mut self, agent: &str) {
        use crate::sessions::terminal::Status;
        self.shell_generation += 1;
        let generation = self.shell_generation;
        let Some(shell) = self.shells.get_mut(agent) else {
            return;
        };
        shell.generation = generation;
        shell.id = None;
        shell.attached = false;
        shell.input_busy = false;
        shell.resize_busy = false;
        shell.resize_pending = false;
        let (cwd, (cols, rows)) = (shell.cwd.clone(), shell.size);
        self.set_terminal(agent, |t| {
            t.status = Status::Starting;
            t.error = None;
            t.shell = None;
        });
        let shown = cwd.clone();
        self.set_terminal(agent, |t| t.cwd = shown);
        let backend = self.backend.clone();
        let (epoch, agent) = (self.epoch, agent.to_owned());
        self.push_in_flight(Box::pin(async move {
            // The shared default shell, read fresh: a change in Settings (here
            // or on desktop) applies to the next shell; running ones keep theirs.
            // An unreadable setting fails the start rather than guessing a shell.
            let result = match backend.call(methods::CONFIG_GET, json!({})).await {
                Ok(config) => {
                    let shell = crate::sessions::terminal::configured_shell(&config);
                    let params = crate::sessions::terminal::create_params(&cwd, cols, rows, &shell);
                    backend.call(methods::TERMINALS_CREATE, params).await
                }
                Err(error) => Err(error),
            };
            Completion::Terminal(epoch, agent, generation, ShellStep::Created(result))
        }));
    }

    async fn attach_shell(&mut self, agent: &str) {
        use crate::sessions::terminal::Status;
        let Some(shell) = self.shells.get_mut(agent) else {
            return;
        };
        let Some(id) = shell.id.clone() else {
            return;
        };
        shell.attached = true;
        shell.last_keepalive = Instant::now();
        let generation = shell.generation;
        // Whatever arrives next is the attach's replay of the whole screen.
        self.view.sessions.terminal_feed.reset(&id);
        self.set_terminal(agent, |t| {
            t.status = Status::Attaching;
            t.error = None;
            t.shell = Some(id.clone());
            t.attach += 1;
        });
        // Subscribe before attaching: the replay is published immediately.
        self.subscribe().await;
        let backend = self.backend.clone();
        let (epoch, agent) = (self.epoch, agent.to_owned());
        self.push_in_flight(Box::pin(async move {
            let result = backend
                .call(methods::SESSIONS_ATTACH_TERMINAL, json!({"sessionId":id}))
                .await;
            Completion::Terminal(epoch, agent, generation, ShellStep::Attached(result))
        }));
    }

    fn flush_input(&mut self, agent: &str) {
        let Some(shell) = self.shells.get_mut(agent) else {
            return;
        };
        let Some(id) = shell.id.clone() else {
            return;
        };
        if shell.input_busy || shell.input.is_empty() || !self.view.shell.connected {
            return;
        }
        shell.input_busy = true;
        let bytes = std::mem::take(&mut shell.input);
        let generation = shell.generation;
        let backend = self.backend.clone();
        let (epoch, agent) = (self.epoch, agent.to_owned());
        self.push_in_flight(Box::pin(async move {
            use base64::Engine;
            let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
            let result = backend
                .call(
                    methods::SESSIONS_TERMINAL_INPUT,
                    json!({"sessionId":id,"bytesB64":encoded}),
                )
                .await;
            Completion::Terminal(epoch, agent, generation, ShellStep::Input(result))
        }));
    }

    fn flush_resize(&mut self, agent: &str) {
        let Some(shell) = self.shells.get_mut(agent) else {
            return;
        };
        let Some(id) = shell.id.clone() else {
            return;
        };
        if shell.resize_busy || !shell.resize_pending || !self.view.shell.connected {
            return;
        }
        shell.resize_busy = true;
        shell.resize_pending = false;
        let (cols, rows) = shell.size;
        let generation = shell.generation;
        let backend = self.backend.clone();
        let (epoch, agent) = (self.epoch, agent.to_owned());
        self.push_in_flight(Box::pin(async move {
            let result = backend
                .call(
                    methods::SESSIONS_TERMINAL_RESIZE,
                    json!({"sessionId":id,"cols":cols,"rows":rows}),
                )
                .await;
            {
                let _ = result;
                Completion::Terminal(epoch, agent, generation, ShellStep::Resized)
            }
        }));
    }

    fn keep_terminals_alive(&mut self) {
        let due: Vec<_> = self
            .shells
            .iter_mut()
            .filter(|(_, s)| s.attached && s.last_keepalive.elapsed() >= TERMINAL_KEEPALIVE)
            .filter_map(|(agent, s)| {
                s.last_keepalive = Instant::now();
                Some((agent.clone(), s.id.clone()?, s.generation))
            })
            .collect();
        for (agent, id, generation) in due {
            let backend = self.backend.clone();
            let epoch = self.epoch;
            self.push_in_flight(Box::pin(async move {
                let result = backend
                    .call(
                        methods::SESSIONS_TERMINAL_KEEPALIVE,
                        json!({"sessionId":id}),
                    )
                    .await;
                Completion::Terminal(epoch, agent, generation, ShellStep::Keepalive(result))
            }));
        }
    }

    fn agent_of_shell(&self, id: &str) -> Option<String> {
        self.shells
            .iter()
            .find(|(_, s)| s.id.as_deref() == Some(id))
            .map(|(agent, _)| agent.clone())
    }

    async fn terminal_bytes(&mut self, id: &str, data: &Value) {
        use base64::Engine;
        let Some(agent) = self.agent_of_shell(id) else {
            return;
        };
        if !self.shells[&agent].attached {
            return;
        }
        let Some(bytes) = data
            .as_str()
            .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
        else {
            return;
        };
        if self.view.sessions.terminal_feed.push(id, &bytes) {
            // Only a status change republishes; the bytes wake the window
            // through the feed.
            match self
                .view
                .sessions
                .terminals
                .get(agent.as_str())
                .map(|t| t.status)
            {
                Some(crate::sessions::terminal::Status::Attaching) => self
                    .set_terminal(&agent, |t| {
                        t.status = crate::sessions::terminal::Status::Live
                    }),
                None => self.set_terminal(&agent, |_| {}),
                Some(_) => {}
            }
        } else {
            // The window fell behind; a fresh attach replays the screen.
            self.attach_shell(&agent).await;
        }
    }

    /// `pty.exit` (the shell ended) or `pty.desync` (its stream broke).
    async fn terminal_signal(&mut self, id: &str, exited: bool) {
        let Some(agent) = self.agent_of_shell(id) else {
            return;
        };
        if exited {
            self.shell_ended(&agent, id).await;
        } else if self.shells[&agent].attached {
            self.attach_shell(&agent).await;
        }
    }

    async fn shell_ended(&mut self, agent: &str, id: &str) {
        if let Some(shell) = self.shells.get_mut(agent) {
            shell.id = None;
            shell.attached = false;
            shell.input.clear();
        }
        self.retired_shells.insert(id.to_owned());
        self.set_terminal(agent, |t| {
            t.status = crate::sessions::terminal::Status::Exited;
            t.shell = None;
        });
        self.subscribe().await;
    }

    async fn terminal_done(&mut self, agent: String, generation: u64, step: ShellStep) {
        use crate::sessions::terminal::Status;
        if self
            .shells
            .get(&agent)
            .is_none_or(|s| s.generation != generation)
        {
            return;
        }
        match step {
            ShellStep::Created(result) => {
                let id = result.and_then(|v| {
                    v["sessionId"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned)
                        .ok_or_else(|| anyhow!("The hub started no shell (no session id)."))
                });
                match id {
                    Ok(id) => {
                        self.forget_shell_row(&id);
                        let shell = self.shells.get_mut(&agent).unwrap();
                        shell.id = Some(id.clone());
                        self.set_terminal(&agent, |t| t.shell = Some(id));
                        if self.shells[&agent].wanted {
                            self.attach_shell(&agent).await;
                        } else {
                            self.set_terminal(&agent, |t| t.status = Status::Detached);
                        }
                        self.flush_input(&agent);
                    }
                    Err(error) => self.set_terminal(&agent, |t| {
                        t.status = Status::Failed;
                        t.error = Some(format!("Couldn’t start a terminal: {error}"));
                    }),
                }
            }
            ShellStep::Attached(Ok(_)) => {
                self.set_terminal(&agent, |t| {
                    if t.status == Status::Attaching {
                        t.status = Status::Live;
                    }
                });
                self.flush_resize(&agent);
            }
            ShellStep::Attached(Err(error)) => {
                let message = error.to_string();
                let id = self.shells[&agent].id.clone().unwrap_or_default();
                self.shells.get_mut(&agent).unwrap().attached = false;
                if message.contains("no PTY") || message.contains("not found") {
                    // A remembered shell that no longer exists: start over.
                    self.retired_shells.insert(id.clone());
                    self.view.sessions.terminal_feed.forget(&id);
                    if self.shells[&agent].wanted {
                        self.create_shell(&agent);
                    } else {
                        self.shell_ended(&agent, &id).await;
                    }
                } else {
                    self.set_terminal(&agent, |t| {
                        t.status = Status::Failed;
                        t.error = Some(format!("Couldn’t attach to the terminal: {message}"));
                    });
                }
                self.subscribe().await;
            }
            ShellStep::Input(result) => {
                self.shells.get_mut(&agent).unwrap().input_busy = false;
                if let Err(error) = result {
                    self.set_terminal(&agent, |t| {
                        t.error = Some(format!("Input was not delivered: {error}"))
                    });
                } else if self
                    .view
                    .sessions
                    .terminals
                    .get(agent.as_str())
                    .is_some_and(|t| {
                        t.error
                            .as_deref()
                            .is_some_and(|e| e.starts_with("Input was not delivered"))
                    })
                {
                    self.set_terminal(&agent, |t| t.error = None);
                }
                self.flush_input(&agent);
            }
            ShellStep::Resized => {
                self.shells.get_mut(&agent).unwrap().resize_busy = false;
                self.flush_resize(&agent);
            }
            ShellStep::Keepalive(Ok(value)) if value["ok"] == false => {
                // The lease lapsed: re-prime the stream with a replay.
                if self.shells[&agent].attached {
                    self.attach_shell(&agent).await;
                }
            }
            ShellStep::Keepalive(_) => {}
        }
    }

    /// After a reconnect, resume every terminal still on screen.
    async fn reopen_terminals(&mut self) {
        let agents: Vec<_> = self
            .shells
            .iter()
            .filter(|(_, s)| s.wanted)
            .map(|(agent, s)| (agent.clone(), s.id.is_some()))
            .collect();
        for (agent, exists) in agents {
            if exists {
                self.attach_shell(&agent).await;
            } else if self
                .view
                .sessions
                .terminals
                .get(agent.as_str())
                .is_none_or(|t| t.status != crate::sessions::terminal::Status::Exited)
            {
                self.create_shell(&agent);
            }
        }
    }

    fn terminals_disconnected(&mut self) {
        use crate::sessions::terminal::Status;
        let mut changed = Vec::new();
        for (agent, shell) in &mut self.shells {
            shell.attached = false;
            shell.input.clear();
            shell.input_busy = false;
            shell.resize_busy = false;
            if shell.wanted {
                changed.push(agent.clone());
            }
        }
        for agent in changed {
            self.set_terminal(&agent, |t| {
                if t.status != Status::Exited {
                    t.status = Status::Attaching;
                    t.error = Some(
                        "Connection lost. The terminal resumes when the hub reconnects.".into(),
                    );
                }
            });
        }
    }
}
