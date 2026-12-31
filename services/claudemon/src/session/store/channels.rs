//! Managed channels: the per-capability channels a provider driver
//! registers (prompts, decisions, answers, model and permission-mode switches,
//! interrupts, task and conversation controls, status controls, Codex
//! extras) and the store-side submit half of each.

use super::*;
use crate::session::codex_access::CodexAccessHandle;
use workspacer_kernel::CodexAccess;

/// The channels a managed session's provider driver registers, one map per
/// capability. A session without an entry in a map lacks that capability and
/// the caller falls back (restart path, PTY keystrokes, terminate). Owned by
/// [`SessionStore`]; keyed by session id.
#[derive(Clone, Default)]
pub(super) struct ManagedChannels {
    /// Managed (adapter-driven) sessions route user prompts here instead of to a
    /// PTY: the provider adapter's driver task owns the receiver and forwards
    /// each prompt to the agent's own API (e.g. OpenCode's POST message).
    pub(super) inputs: Arc<DashMap<String, ManagedInput>>,
    /// Managed approval decisions (true = approve, false = deny). `/approve`
    /// routes the user's decision here for managed sessions; the adapter's
    /// driver forwards it to the provider (OpenCode permission reply / Codex
    /// JSON-RPC approval response).
    pub(super) decisions: Arc<DashMap<String, mpsc::UnboundedSender<ManagedDecision>>>,
    /// Live-switchable auto-approve policy for managed sessions whose adapter
    /// mediates approvals (codex over the app-server ws). The adapter registers
    /// its shared flag at session start; `/permission-mode` flips it. Sessions
    /// without an entry (opencode/pi, codex rollout fallback) can't switch live.
    pub(super) yolo: Arc<DashMap<String, ManagedYoloHandle>>,
    /// Codex over the app-server: its access level, in place of a `yolo` flag.
    pub(super) codex_access: Arc<DashMap<String, CodexAccessHandle>>,
    /// Live model/effort switch channels for managed sessions whose adapter can
    /// apply one mid-thread (codex over the app-server ws:
    /// `thread/settings/update`; the claude stream driver: `set_model`).
    /// Registered by the adapter at session start;
    /// `POST /sessions/:id/model` sends here. Sessions without an entry
    /// (opencode/pi, codex rollout fallback) can't switch live — the caller
    /// falls back to the restart path.
    pub(super) model: Arc<DashMap<String, mpsc::UnboundedSender<ModelSwitch>>>,
    /// Drivers that confirm a model/effort switch before `/model` answers (see
    /// [`ConfirmedModelSwitch`]); preferred over `model` when present.
    pub(super) confirmed_model: Arc<DashMap<String, mpsc::UnboundedSender<ConfirmedModelSwitch>>>,
    /// Structural AskUserQuestion answers for managed sessions whose driver can
    /// resolve a parked question over its own protocol (the claude stream
    /// driver's `can_use_tool` allow-with-answers). `/answer` routes here when
    /// present instead of writing picker keystrokes to a PTY.
    pub(super) answers: Arc<DashMap<String, mpsc::UnboundedSender<ManagedAnswer>>>,
    /// The same, for questions raised by the `AskUserQuestion` MCP shim
    /// (`daemon::mcp_ask`, [`PendingOwner::Ask`]). Kept apart from the
    /// driver's own channel because a codex driver ALSO parks questions
    /// (`item/tool/requestUserInput`): with one last-writer-wins slot, the
    /// shim's registration replaced the driver's and its unregister then left
    /// the driver with no channel at all. `/answer` routes by the feed that
    /// owns the displayed card.
    ///
    /// This map holds the ONLY strong sender: the waiting caller keeps a weak
    /// one for identity, so removing the entry (a session ending under a held
    /// question, see [`Self::wake_held_asks`]) closes the channel and the
    /// caller returns at once instead of waiting out its hold.
    pub(super) ask_answers: Arc<DashMap<String, mpsc::UnboundedSender<ManagedAnswer>>>,
    /// One FIFO turn per session for [`PendingOwner::Ask`] cards (the MCP ask
    /// shim and a PTY session's held `Elicitation` hooks). The Ask feed has a
    /// single answer channel and parks a single card, so two concurrent
    /// callers used to clobber each other: the second park dropped the first
    /// card and replaced its channel, leaving the first caller held with no
    /// card and no route. A caller now takes the session's turn (a fair tokio
    /// mutex, so arrival order) before it parks and gives it back after its
    /// card is released — the same head-only queue the stream driver keeps.
    pub(super) ask_turns: Arc<DashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Structural permission-mode switches for managed sessions whose driver
    /// speaks Claude's own mode vocabulary (`set_permission_mode` on the
    /// stream control protocol). Present only for the stream driver — codex
    /// keeps its ask/yolo flag in `yolo`.
    pub(super) permission_modes:
        Arc<DashMap<String, mpsc::UnboundedSender<ManagedPermissionSwitch>>>,
    /// Interrupt channels for managed sessions with a structural
    /// SIGINT-equivalent (the stream driver's `interrupt` control request).
    /// `/signal {sigint}` routes here when present.
    pub(super) interrupts: Arc<DashMap<String, mpsc::UnboundedSender<()>>>,
    /// Background-task control for stream sessions (provider pid + the
    /// `stop_task` channel). Absent for every other transport.
    pub(super) task_controls: Arc<DashMap<String, ManagedTaskControl>>,
    /// Conversation-history controls (compact / rewind files / revert) for
    /// managed drivers that speak them (see [`ManagedSessionControl`]).
    pub(super) session_controls: Arc<DashMap<String, mpsc::UnboundedSender<ManagedSessionControl>>>,
    /// Codex ws sessions' extras channel (review, goals, thread name, Windows
    /// sandbox setup) and plan-mode state — see `session::codex_controls`.
    pub(super) codex_controls:
        Arc<DashMap<String, crate::session::codex_controls::CodexControlHandle>>,
    /// Live-status control requests (MCP status/reconnect, fast mode, the
    /// receipt-reporting interrupt) for drivers that implement them. See
    /// [`crate::session::provider_status::StatusControl`].
    pub(super) status_controls:
        Arc<DashMap<String, mpsc::UnboundedSender<crate::session::provider_status::StatusControl>>>,
}

impl ManagedChannels {
    /// Drop every channel a session's driver registered. Removing the prompt
    /// sender drops it (submitters only hold transient clones), so the
    /// driver's `rx.recv()` resolves to `None` and its loop exits. The ask
    /// turn is kept: a caller holding it still has to give it back. Returns
    /// whether a prompt channel was registered.
    pub(super) fn release(&self, session_id: &str) -> bool {
        let existed = self.inputs.remove(session_id).is_some();
        self.decisions.remove(session_id);
        self.model.remove(session_id);
        self.confirmed_model.remove(session_id);
        self.yolo.remove(session_id);
        self.codex_access.remove(session_id);
        self.answers.remove(session_id);
        self.ask_answers.remove(session_id);
        self.permission_modes.remove(session_id);
        self.interrupts.remove(session_id);
        self.task_controls.remove(session_id);
        self.session_controls.remove(session_id);
        self.codex_controls.remove(session_id);
        self.status_controls.remove(session_id);
        existed
    }
}

/// A live model/effort switch request for a managed adapter's driver loop.
/// Either field may be absent — absent means "leave as is".
#[derive(Debug, Clone)]
pub struct ModelSwitch {
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// One prompt bound for a delivery-aware managed driver (see
/// [`SessionStore::register_managed_prompt`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedPrompt {
    pub text: String,
    pub delivery: Delivery,
    pub sender: MessageSender,
    /// The uuid the driver stamps on this message's provider frame, when the
    /// caller chose one (`POST /sessions/:id/message {uuid}`); the driver mints
    /// one otherwise. Claude stream names messages by it in `command_lifecycle`
    /// receipts and interrupt receipts; other drivers ignore it.
    pub uuid: Option<String>,
    /// Validated uploads to show the agent ahead of `text`
    /// ([`crate::session::images`]); empty for an ordinary message.
    pub images: Vec<crate::session::images::ImageInput>,
}

/// A live model/effort switch whose driver answers only once the provider
/// confirmed (or refused) it — the Claude stream driver resolves `reply` from
/// the CLI's `control_response`s, so `POST /sessions/:id/model` reports what
/// actually happened instead of "sent".
#[derive(Debug)]
pub struct ConfirmedModelSwitch {
    pub switch: ModelSwitch,
    pub reply: oneshot::Sender<Result<(), String>>,
}

/// How long `POST /sessions/:id/model` waits for a confirming driver.
pub const MODEL_SWITCH_CONFIRM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// A managed session's prompt channel. Most drivers take bare text; a driver
/// that can honour [`Delivery`] registers the richer channel instead, so the
/// field reaches it without every adapter changing its receiver type.
#[derive(Clone)]
pub(super) enum ManagedInput {
    Text(mpsc::UnboundedSender<String>),
    Prompt(mpsc::UnboundedSender<ManagedPrompt>),
}

impl ManagedInput {
    pub(super) fn send(
        &self,
        text: String,
        delivery: Delivery,
        sender: MessageSender,
        uuid: Option<String>,
        images: Vec<crate::session::images::ImageInput>,
    ) -> bool {
        match self {
            Self::Text(tx) => tx
                .send(crate::session::images::with_markers(text, &images))
                .is_ok(),
            Self::Prompt(tx) => tx
                .send(ManagedPrompt {
                    text,
                    delivery,
                    sender,
                    uuid,
                    images,
                })
                .is_ok(),
        }
    }
}

/// The user's answer to a managed session's approval card, as it travels
/// to the driver: everything rides in ONE message so no other client's
/// decision can pick up a flag meant for this one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ManagedDecision {
    pub approve: bool,
    /// The `raw.always_options[].id` the user picked ("Always allow …"):
    /// the driver grants exactly that option, and drops the decision when the
    /// card at the head of its queue no longer offers it. `None` is a plain
    /// yes/no — what the legacy `decision:"always"` also is.
    pub always_option: Option<String>,
    /// The note given with a deny (trimmed, at most 4000 chars).
    pub note: Option<String>,
    /// The `raw.pending_id` of the card the user decided. A driver drops a
    /// decision naming a card that is no longer at the head of its queue.
    /// `None` (older clients) answers the head, as before.
    pub request_id: Option<String>,
}

impl From<bool> for ManagedDecision {
    fn from(approve: bool) -> Self {
        Self {
            approve,
            ..Self::default()
        }
    }
}

/// A structural answer to a managed session's pending `AskUserQuestion` —
/// the same vocabulary `POST /sessions/:id/answer` accepts for PTY sessions
/// (option number, free text, or one answer per question), forwarded to the
/// driver instead of being typed into a picker.
#[derive(Debug, Clone, Default)]
pub struct ManagedAnswer {
    /// 1-indexed option for the current (or only) question.
    pub option: Option<u8>,
    /// Free-form text answer.
    pub text: Option<String>,
    /// For multi-question prompts: one answer per question in order — an
    /// option number rendered as a string (`"2"`) or free-form text.
    pub answers: Option<Vec<String>>,
    /// Optional per-answer kind tags, index-aligned with `answers`: each entry
    /// is `"option"` (the string is a 1-indexed option number to map to its
    /// label) or `"text"` (the string is a literal free-text answer, never
    /// numerically remapped). Absent/empty → fall back to the numeric-guess
    /// heuristic (`answered_input`), which is what the TUI and older clients
    /// rely on since they only send bare `answers`.
    pub answer_kinds: Option<Vec<String>>,
    /// The `raw.pending_id` of the question card being answered. A driver
    /// drops an answer naming a card that is no longer at the head of its
    /// queue; `None` (older clients) answers the head, as before.
    pub request_id: Option<String>,
}

/// A live permission-mode switch bound for a managed driver that applies
/// Claude's own modes structurally. The driver resolves `reply` with the mode
/// the CLI confirmed, or the CLI's error string — so `/permission-mode` can
/// answer with verified truth rather than fire-and-forget.
#[derive(Debug)]
pub struct ManagedPermissionSwitch {
    pub mode: String,
    pub reply: oneshot::Sender<Result<String, String>>,
}

/// A request to stop one background task through the provider's own control
/// protocol (the stream CLI's `stop_task`). `reply` carries the CLI's verdict
/// so the caller answers with what actually happened, not fire-and-forget.
#[derive(Debug)]
pub struct ManagedTaskStop {
    pub task_id: String,
    pub reply: oneshot::Sender<Result<(), String>>,
}

/// One conversation-history control, performed by the session's driver
/// through its provider's own protocol.
///
/// The two "go back" actions are deliberately different operations with
/// different names, because the providers offer different halves:
/// `RewindFiles` restores FILES to a user message and leaves the conversation
/// alone (Claude's `rewind_files`); `Revert` drops conversation TURNS and
/// leaves files alone (Codex's `thread/revert`). A driver answers an action
/// its provider lacks with an error naming the alternative.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionControlAction {
    /// Summarize the conversation so far (Claude `/compact`, Codex
    /// `thread/compact/start`). `instructions` is Claude's optional focus.
    Compact { instructions: Option<String> },
    /// Restore files to their state at `user_message_id` (Claude). `dry_run`
    /// previews without touching anything.
    RewindFiles {
        user_message_id: String,
        dry_run: bool,
    },
    /// Drop a turn and every later one from the thread's history (Codex):
    /// `before_turn_id` names it directly, or `user_message_id` names the
    /// user message whose turn it is.
    Revert {
        user_message_id: Option<String>,
        before_turn_id: Option<String>,
    },
    /// Where a fork that continues from BEFORE `user_message_id` must cut
    /// this session's history, in the provider's own terms (Codex:
    /// `{lastTurnId}`). Read-only.
    ForkPoint { user_message_id: String },
    /// How this session's CLI runs now (its launch, with the model and
    /// effort switched to since), to ask a read-only fork of it a question
    /// (Claude stream). Read-only.
    LaunchConfig,
}

/// A [`SessionControlAction`] plus where its verdict goes: the provider's
/// own result object, or its error text.
#[derive(Debug)]
pub struct ManagedSessionControl {
    pub action: SessionControlAction,
    pub reply: oneshot::Sender<Result<Value, String>>,
}

/// What a stream driver exposes for its session's background tasks: the
/// provider process id (the root every task-process proof is anchored to) and
/// the structural stop channel.
#[derive(Clone)]
pub struct ManagedTaskControl {
    pub provider_pid: Option<u32>,
    pub stop: mpsc::UnboundedSender<ManagedTaskStop>,
}

/// A managed session's approval policy, shared with its driver task.
#[derive(Clone)]
pub struct ManagedYoloHandle {
    /// Read by the adapter at each approval request: `true` = auto-approve.
    pub live: Arc<std::sync::atomic::AtomicBool>,
    /// Whether the provider's own process was spawned in bypass mode. If so,
    /// approvals are skipped at the source and flipping `live` off can't bring
    /// them back — yolo→ask needs a restart.
    pub spawned_yolo: bool,
}

impl SessionStore {
    /// Register the prompt channel for a managed session. Prompts submitted via
    /// `submit_message` are forwarded here (the adapter's driver task owns the
    /// receiver).
    pub fn register_managed_input(&self, session_id: &str, tx: mpsc::UnboundedSender<String>) {
        self.register_managed_channel(session_id, ManagedInput::Text(tx));
    }

    /// [`Self::register_managed_input`] for a driver that honours
    /// [`Delivery`]: each prompt arrives with the delivery its sender asked for.
    pub fn register_managed_prompt(
        &self,
        session_id: &str,
        tx: mpsc::UnboundedSender<ManagedPrompt>,
    ) {
        self.register_managed_channel(session_id, ManagedInput::Prompt(tx));
    }

    pub(super) fn register_managed_channel(&self, session_id: &str, tx: ManagedInput) {
        // Held until the queue is drained: a message sent meanwhile must not
        // overtake it.
        let slot = self.channels.inputs.entry(session_id.to_string());
        let tx = slot.insert(tx);
        // Drain anything queued BEFORE this channel existed — in practice the
        // spawn payload's `first_message` (see `queue_first_message`).
        //
        // This is the only place a managed session's queue can be drained, and
        // it has to be here: `register_managed` marks the row `Input` up front
        // (so the card is not born "connecting"), but no PTY wrapper is ever
        // attached and no hook `Input` transition arrives, so neither of the
        // PTY drains — `ingest`'s `became_input` flush nor `send_message_now` —
        // ever fires for it. A message left in the queue would sit there until
        // the session stopped and `clear_pending_messages` dropped it: silent
        // loss, and the worker idles forever with no prompt.
        //
        // Ordering is what makes the first message race-free: the daemon
        // enqueues it while still inside the spawn handler, before the 200, and
        // this drain runs the instant the driver's channel is live. There is no
        // gap in between for the caller to have to guess at.
        for (text, uuid) in self.take_pending_prompts(session_id) {
            if !tx.send(
                text,
                Delivery::Steer,
                MessageSender::Human,
                uuid,
                Vec::new(),
            ) {
                tracing::warn!(session_id, "managed prompt channel closed before the queued first message could be delivered");
                break;
            }
        }
    }

    /// Register the structural AskUserQuestion answer channel for a managed
    /// session (the stream driver resolves the parked `can_use_tool` with the
    /// user's choices).
    pub fn register_managed_answer(
        &self,
        session_id: &str,
        tx: mpsc::UnboundedSender<ManagedAnswer>,
    ) {
        self.channels.answers.insert(session_id.to_string(), tx);
    }

    /// Remove the structural answer channel — but only if it is still the one
    /// this caller registered (`same_channel`), so a stale caller cannot
    /// clobber a newer registration: last writer wins on register, so only
    /// the last writer may unregister.
    pub fn unregister_managed_answer_if(
        &self,
        session_id: &str,
        tx: &mpsc::UnboundedSender<ManagedAnswer>,
    ) {
        self.channels
            .answers
            .remove_if(session_id, |_, existing| existing.same_channel(tx));
    }

    /// Register the answer channel for a question the `AskUserQuestion` MCP
    /// shim parked ([`PendingOwner::Ask`]). Separate from the driver's
    /// [`Self::register_managed_answer`] so neither feed can unseat the other.
    pub fn register_ask_answer(&self, session_id: &str, tx: mpsc::UnboundedSender<ManagedAnswer>) {
        self.channels.ask_answers.insert(session_id.to_string(), tx);
    }

    /// Remove the shim's answer channel if it is still this caller's. Callers
    /// take the session's [`Self::ask_turn`] first, so only one is ever
    /// registered; the identity check keeps a late caller from removing a
    /// successor's channel all the same.
    pub fn unregister_ask_answer_if(
        &self,
        session_id: &str,
        tx: &mpsc::UnboundedSender<ManagedAnswer>,
    ) {
        self.channels
            .ask_answers
            .remove_if(session_id, |_, existing| existing.same_channel(tx));
    }

    /// The session's FIFO turn for parking an [`PendingOwner::Ask`] card (see
    /// `ask_turns`). Lock it before parking; drop the guard after release.
    pub(crate) fn ask_turn(&self, session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.channels
            .ask_turns
            .entry(session_id.to_string())
            .or_default()
            .clone()
    }

    /// The session's slot was wiped because the session ended or restarted:
    /// close the Ask answer channel so a held question (an MCP ask, a PTY
    /// elicitation hook) returns now rather than waiting out its hold with no
    /// card on screen. A no-op while an Ask card is still parked.
    pub(super) fn wake_held_asks(&self, session_id: &str, state: &SessionState) {
        if !state.holds_card_of(PendingOwner::Ask) {
            self.channels.ask_answers.remove(session_id);
        }
    }

    /// Forward an AskUserQuestion answer to a managed session's driver.
    /// Returns false (so `/answer` falls through to the PTY keystroke path)
    /// when this session has no structural answer channel.
    pub fn submit_managed_answer(&self, session_id: &str, answer: ManagedAnswer) -> bool {
        if let Some(engine) = self.engines.bound(session_id) {
            return engine.answer(self, session_id, answer);
        }
        self.native_submit_managed_answer(session_id, answer)
    }
    pub(crate) fn native_submit_managed_answer(
        &self,
        session_id: &str,
        answer: ManagedAnswer,
    ) -> bool {
        // Route to the feed whose question is on the card — and ONLY to it.
        // Falling back to the other feed when the owner's channel is gone
        // would hand the answer to a feed that is not asking (the shim
        // unregistering a beat before its card is released, say), so a
        // known owner without a channel is a refusal, not a guess. With no
        // owner yet (an answer racing the shim's own park) the shim's channel
        // is preferred, then the driver's.
        let owner = self.states.get(session_id).and_then(|s| s.pending_owner());
        let tx = match owner {
            Some(PendingOwner::Primary) => self.channels.answers.get(session_id).map(|t| t.clone()),
            Some(PendingOwner::Ask) => self.channels.ask_answers.get(session_id).map(|t| t.clone()),
            None => self
                .channels
                .ask_answers
                .get(session_id)
                .or_else(|| self.channels.answers.get(session_id))
                .map(|t| t.clone()),
        };
        match tx {
            Some(tx) => tx.send(answer).is_ok(),
            None => false,
        }
    }

    /// Register the structural permission-mode channel for a managed session
    /// whose driver speaks Claude's own mode vocabulary (stream driver).
    pub fn register_managed_permission_mode(
        &self,
        session_id: &str,
        tx: mpsc::UnboundedSender<ManagedPermissionSwitch>,
    ) {
        self.channels
            .permission_modes
            .insert(session_id.to_string(), tx);
    }

    /// Whether this managed session can switch Claude permission modes
    /// structurally (drives `/permission-mode` routing).
    pub fn has_managed_permission_mode(&self, session_id: &str) -> bool {
        self.channels.permission_modes.contains_key(session_id)
    }

    /// Forward a structural permission-mode switch to the driver. Returns
    /// false when the session has no such channel (or the driver is gone).
    pub fn submit_managed_permission_mode(
        &self,
        session_id: &str,
        switch: ManagedPermissionSwitch,
    ) -> bool {
        match self.channels.permission_modes.get(session_id) {
            Some(tx) => tx.send(switch).is_ok(),
            None => false,
        }
    }

    /// Register the structural interrupt channel for a managed session (the
    /// stream driver's SIGINT equivalent — an `interrupt` control request).
    pub fn register_managed_interrupt(&self, session_id: &str, tx: mpsc::UnboundedSender<()>) {
        self.channels.interrupts.insert(session_id.to_string(), tx);
    }

    /// Register a driver's live-status control channel (see
    /// [`crate::session::provider_status::StatusControl`]).
    pub fn register_managed_status_control(
        &self,
        session_id: &str,
        tx: mpsc::UnboundedSender<crate::session::provider_status::StatusControl>,
    ) {
        self.channels
            .status_controls
            .insert(session_id.to_string(), tx);
    }

    /// Hand a live-status request to the session's driver. `Err` gives the
    /// request back when the session has no such driver (or it is gone), so
    /// the caller can answer with that instead of waiting.
    pub fn submit_status_control(
        &self,
        session_id: &str,
        control: crate::session::provider_status::StatusControl,
    ) -> Result<(), crate::session::provider_status::StatusControl> {
        let Some(tx) = self
            .channels
            .status_controls
            .get(session_id)
            .map(|tx| tx.clone())
        else {
            return Err(control);
        };
        tx.send(control).map_err(|error| error.0)
    }

    /// Whether the session's driver takes live-status requests.
    pub fn has_status_control(&self, session_id: &str) -> bool {
        self.channels.status_controls.contains_key(session_id)
    }

    /// Register a stream session's background-task control (see
    /// [`ManagedTaskControl`]).
    pub fn register_managed_task_control(&self, session_id: &str, control: ManagedTaskControl) {
        self.channels
            .task_controls
            .insert(session_id.to_string(), control);
    }

    /// Register a managed driver's conversation-history control channel.
    pub fn register_managed_session_control(
        &self,
        session_id: &str,
        tx: mpsc::UnboundedSender<ManagedSessionControl>,
    ) {
        self.channels
            .session_controls
            .insert(session_id.to_string(), tx);
    }

    /// The live history-control channel for a session, if its driver has one.
    pub fn managed_session_control(
        &self,
        session_id: &str,
    ) -> Option<mpsc::UnboundedSender<ManagedSessionControl>> {
        self.channels
            .session_controls
            .get(session_id)
            .map(|c| c.value().clone())
    }

    /// The live task control for a session, if its driver offers one.
    pub fn managed_task_control(&self, session_id: &str) -> Option<ManagedTaskControl> {
        self.channels
            .task_controls
            .get(session_id)
            .map(|c| c.value().clone())
    }

    /// Register a codex ws session's extras channel (see
    /// `session::codex_controls`).
    pub fn register_codex_control(
        &self,
        session_id: &str,
        handle: crate::session::codex_controls::CodexControlHandle,
    ) {
        self.channels
            .codex_controls
            .insert(session_id.to_string(), handle);
    }

    /// The live codex extras channel for a session, if its driver offers one.
    pub fn codex_control(
        &self,
        session_id: &str,
    ) -> Option<crate::session::codex_controls::CodexControlHandle> {
        self.channels
            .codex_controls
            .get(session_id)
            .map(|c| c.value().clone())
    }

    /// Interrupt a managed session's current turn. Returns false when the
    /// session has no structural interrupt (caller falls back to the PTY /
    /// terminate paths).
    pub fn interrupt_managed(&self, session_id: &str) -> bool {
        if let Some(engine) = self.engines.bound(session_id) {
            return engine.cancel(self, session_id);
        }
        self.native_interrupt_managed(session_id)
    }

    pub(crate) fn native_interrupt_managed(&self, session_id: &str) -> bool {
        match self.channels.interrupts.get(session_id) {
            Some(tx) => tx.send(()).is_ok(),
            None => false,
        }
    }

    /// Register the approval-decision channel for a managed session. `/approve`
    /// routes the user's yes/no here (the adapter forwards it to the provider).
    pub fn register_managed_decision(
        &self,
        session_id: &str,
        tx: mpsc::UnboundedSender<ManagedDecision>,
    ) {
        self.channels.decisions.insert(session_id.to_string(), tx);
    }

    /// Register the live model-switch channel for a managed session whose
    /// adapter can apply one mid-thread (codex: `thread/settings/update`).
    pub fn register_managed_model_switch(
        &self,
        session_id: &str,
        tx: mpsc::UnboundedSender<ModelSwitch>,
    ) {
        self.channels.model.insert(session_id.to_string(), tx);
    }

    /// Register a driver that confirms model/effort switches (see
    /// [`ConfirmedModelSwitch`]). Also register the plain channel: other
    /// callers only check that one for "can switch live".
    pub fn register_managed_confirmed_model_switch(
        &self,
        session_id: &str,
        tx: mpsc::UnboundedSender<ConfirmedModelSwitch>,
    ) {
        self.channels
            .confirmed_model
            .insert(session_id.to_string(), tx);
    }

    /// Switch through a confirming driver and wait (bounded) for its verdict.
    /// `None` when this session has no confirming driver, so the caller uses
    /// [`Self::set_managed_model`]; `Some(Err)` when the provider refused, the
    /// driver went away, or no answer came within `timeout`.
    pub async fn set_managed_model_confirmed(
        &self,
        session_id: &str,
        switch: ModelSwitch,
        timeout: std::time::Duration,
    ) -> Option<Result<(), String>> {
        let tx = self
            .channels
            .confirmed_model
            .get(session_id)
            .map(|tx| tx.clone())?;
        let (reply, answer) = oneshot::channel();
        if tx.send(ConfirmedModelSwitch { switch, reply }).is_err() {
            return Some(Err("the session's driver is gone".into()));
        }
        Some(match tokio::time::timeout(timeout, answer).await {
            Ok(Ok(verdict)) => verdict,
            Ok(Err(_)) => Err("the session's driver dropped the switch unanswered".into()),
            Err(_) => Err(format!(
                "the provider did not confirm the switch within {}s",
                timeout.as_secs()
            )),
        })
    }

    /// Live-switch a managed session's model/effort without a restart. Err when
    /// the session has no switch channel (provider can't do it live — opencode/
    /// pi, or codex running on the rollout fallback) so the caller can offer
    /// the restart path instead.
    pub fn set_managed_model(
        &self,
        session_id: &str,
        switch: ModelSwitch,
    ) -> Result<(), &'static str> {
        match self.channels.model.get(session_id) {
            Some(tx) if tx.send(switch).is_ok() => Ok(()),
            _ => {
                Err("this session's provider can't switch models live — restart with the new model")
            }
        }
    }

    /// Forward an approval decision to a managed session's adapter. Returns
    /// false (so the caller falls through to the Claude hook path) when this
    /// isn't a managed session. A bare `bool` is a plain yes/no with no note,
    /// option or card binding.
    pub fn submit_managed_decision(
        &self,
        session_id: &str,
        decision: impl Into<ManagedDecision>,
    ) -> bool {
        let decision = decision.into();
        if let Some(engine) = self.engines.bound(session_id) {
            return engine.decide(self, session_id, decision);
        }
        self.native_submit_managed_decision(session_id, decision)
    }

    pub(crate) fn native_submit_managed_decision(
        &self,
        session_id: &str,
        decision: ManagedDecision,
    ) -> bool {
        match self.channels.decisions.get(session_id) {
            Some(tx) => tx.send(decision).is_ok(),
            None => false,
        }
    }

    pub(super) fn managed_input(&self, session_id: &str) -> Option<ManagedInput> {
        self.channels.inputs.get(session_id).map(|e| e.clone())
    }

    /// Register a managed session's live approval-policy flag. The adapter
    /// keeps the `Arc` and reads it at every approval request; `spawned_yolo`
    /// records whether the provider process itself was started in bypass mode
    /// (in which case approvals can't be re-enabled live).
    pub fn register_managed_yolo(
        &self,
        session_id: &str,
        live: Arc<std::sync::atomic::AtomicBool>,
        spawned_yolo: bool,
    ) {
        self.channels.yolo.insert(
            session_id.to_string(),
            ManagedYoloHandle { live, spawned_yolo },
        );
    }

    /// Register a Codex session's live access level.
    pub fn register_codex_access(&self, session_id: &str, handle: CodexAccessHandle) {
        self.channels
            .codex_access
            .insert(session_id.to_string(), handle);
    }

    /// Whether this session takes Codex's access levels, not only `ask` and
    /// `yolo`.
    pub fn has_codex_access(&self, session_id: &str) -> bool {
        self.channels.codex_access.contains_key(session_id)
    }

    /// Switch a Codex session to `mode` (one of its levels, or `plan`, which
    /// keeps the level). A headless session states the level on its next turn.
    fn set_codex_access(
        &self,
        session_id: &str,
        handle: &CodexAccessHandle,
        mode: &str,
    ) -> Result<&'static str, PermissionSwitchError> {
        let current = handle.live.get();
        let collaboration = self
            .codex_control(session_id)
            .map(|control| control.collaboration)
            .filter(|c| c.is_available());
        let plan = mode == "plan";
        let level = if plan {
            if collaboration.is_none() {
                return Err(PermissionSwitchError::PlanUnavailable);
            }
            current
        } else {
            let level = CodexAccess::known(mode).ok_or(PermissionSwitchError::Managed)?;
            // A client that does not know a sandboxed level turns plan mode
            // off with `ask`. That is not a choice of more access.
            let leaves_plan = collaboration.as_ref().is_some_and(|c| c.is_plan());
            if level == CodexAccess::Ask && leaves_plan && current.is_sandboxed() {
                current
            } else {
                level
            }
        };
        if !handle.can_switch(level) {
            let current = current.as_str();
            return Err(if level == CodexAccess::Ask {
                PermissionSwitchError::ManagedUnavailable { current }
            } else {
                PermissionSwitchError::TerminalAccess { current }
            });
        }
        if level != current {
            // On disk first: an engine that takes this session over must not
            // bring back a level that was taken away.
            crate::providers::codex_rollout::record_access(session_id, Some(level));
            handle.live.set(level);
        }
        self.set_observed_permission_mode(session_id, level.as_str());
        if let Some(c) = collaboration {
            c.set_plan(plan);
            let label = if plan { "plan" } else { "default" };
            self.set_collaboration_mode(session_id, Some(label));
        }
        Ok(level.as_str())
    }

    /// Live-switch a managed session's permission mode (`"ask"` / `"yolo"`, and
    /// for Codex its other access levels).
    ///
    /// `ask → yolo` always works: the adapter starts auto-approving the
    /// provider's approval requests (already-parked requests stay parked for
    /// the user — only *new* ones auto-approve). `yolo → ask` works only when
    /// the provider process wasn't itself spawned in bypass mode; otherwise it
    /// never sends approval requests and the switch would be a silent no-op —
    /// reported as `ManagedUnavailable` so the caller can offer a restart.
    pub fn set_managed_permission_mode(
        &self,
        session_id: &str,
        mode: &str,
    ) -> Result<&'static str, PermissionSwitchError> {
        if !self.is_managed(session_id) {
            return if self.states.contains_key(session_id) {
                Err(PermissionSwitchError::NoWrapper)
            } else {
                Err(PermissionSwitchError::NoSession)
            };
        }
        let codex = self
            .channels
            .codex_access
            .get(session_id)
            .map(|h| h.clone());
        if let Some(handle) = codex {
            return self.set_codex_access(session_id, &handle, mode);
        }
        let Some(handle) = self.channels.yolo.get(session_id).map(|h| h.clone()) else {
            return Err(PermissionSwitchError::Managed);
        };
        // Codex plan mode (`collaborationMode`, experimental opt-in) rides
        // BESIDE the approval flag: `plan` keeps the approval posture and
        // starts the next turns in Codex's plan collaboration mode; `ask` /
        // `yolo` leave it. A `plan` switch therefore answers with the posture
        // (`ask`/`yolo`) it kept — the plan half is the snapshot's
        // `collaboration_mode` — so a client can show both.
        let collaboration = self.codex_control(session_id).map(|c| c.collaboration);
        let result = match mode {
            "yolo" => {
                handle
                    .live
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                Ok("yolo")
            }
            "ask" => {
                if handle.spawned_yolo {
                    return Err(PermissionSwitchError::ManagedUnavailable { current: "yolo" });
                }
                handle
                    .live
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                Ok("ask")
            }
            "plan" => match &collaboration {
                Some(c) if c.is_available() => {
                    Ok(if handle.live.load(std::sync::atomic::Ordering::Relaxed) {
                        "yolo"
                    } else {
                        "ask"
                    })
                }
                _ => return Err(PermissionSwitchError::PlanUnavailable),
            },
            _ => Err(PermissionSwitchError::Managed),
        };
        if let (Ok(_), Some(c)) = (&result, collaboration.filter(|c| c.is_available())) {
            let plan = mode == "plan";
            c.set_plan(plan);
            let label = if plan { "plan" } else { "default" };
            self.set_collaboration_mode(session_id, Some(label));
        }
        result
    }
}
