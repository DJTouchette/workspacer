//! Chat message submission: the deferred queue held until a session reaches
//! its prompt, the guarded flush and its submit-verify ladder.

use super::composer::{Draft, Look};
use super::*;

/// Max deferred inputs held per session while it isn't yet accepting input.
/// Bounds memory if a session never reaches `Input` (e.g. stuck on startup);
/// the oldest ordinary chat is dropped (with a warning) past this, while an
/// accepted PTY model control is retained. A queue full of controls refuses
/// new input. In practice the queue holds 0–1, so the cap only bites on a
/// genuinely wedged session.
pub(super) const MAX_PENDING_MESSAGES: usize = 32;

/// Private provenance for deferred input. This deliberately never reaches a
/// session snapshot or SQLite: only the structural PTY model route may mint a
/// protected entry, while ordinary chat remains ordinary regardless of text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PendingMessageKind {
    Chat,
    PtyModelControl,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PendingMessage {
    pub(super) text: String,
    pub(super) kind: PendingMessageKind,
    /// The frame uuid the caller was told (`message_uuid`) for a message
    /// held before its managed driver registered; the drain hands it to the
    /// driver so the reported uuid is the one actually sent.
    uuid: Option<String>,
}

impl PendingMessage {
    pub(super) fn chat(text: String, uuid: Option<String>) -> Self {
        Self {
            text,
            kind: PendingMessageKind::Chat,
            uuid,
        }
    }

    pub(super) fn pty_model_control(text: String) -> Self {
        Self {
            text,
            kind: PendingMessageKind::PtyModelControl,
            uuid: None,
        }
    }

    pub(super) fn is_protected(&self) -> bool {
        self.kind == PendingMessageKind::PtyModelControl
    }
}

/// Delay between an `Input` transition and the pending-message flush. The
/// transition is announced by a *hook* (Stop / SessionStart), and Claude Code
/// runs hooks while the turn is still closing — its composer isn't back at the
/// prompt yet. Injecting at that instant types the message into the box but
/// the submitting Enter is treated as mid-turn input and swallowed, leaving
/// the text stranded in the TUI (the "GUI send lands in the TUI box" bug).
pub(super) const FLUSH_DELAY_MS: u64 = 300;

/// Grace period after a flushed send before verifying the submit took. A
/// successful submit flips the session to `Responding` (UserPromptSubmit
/// hook); still `Input` after this long means the Enter was swallowed and the
/// text is sitting in the composer — a bare CR then submits it.
pub(super) const SUBMIT_VERIFY_DELAY_MS: u64 = 1000;
/// How many corrective bare-CR passes the verify loop makes before giving up.
/// Each pass waits [`SUBMIT_VERIFY_DELAY_MS`] and only fires while the session
/// is still `Input` (a CR on an empty prompt is a no-op, so a spurious pass is
/// harmless); two passes cover an Enter swallowed twice in a row.
pub(super) const SUBMIT_VERIFY_ATTEMPTS: u32 = 2;
/// How a chat message sent to a RUNNING managed session should land.
///
/// The wire spelling (`"steer"` / `"now"`) is shared by the hub's
/// `sessions.sendMessage {delivery}`, `POST /sessions/:id/message {delivery}`
/// and the embedded `Command::Message`; absent means [`Delivery::Steer`].
/// A provider without a native distinction treats both as a normal send.
///
/// * `Steer` — read in the same turn once the running tool calls finish
///   (Claude: `priority: "next"`); starts the next turn if the turn ends first.
/// * `Now` — reach the agent immediately: Claude moves background-capable work
///   to the background (or interrupts) and reads the message in this turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    #[default]
    Steer,
    Now,
}

impl Delivery {
    /// Parse the wire spelling; `None` for anything outside the vocabulary so
    /// callers reject rather than silently downgrade an unknown mode.
    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "steer" => Some(Self::Steer),
            "now" => Some(Self::Now),
            _ => None,
        }
    }

    pub fn as_wire(self) -> &'static str {
        match self {
            Self::Steer => "steer",
            Self::Now => "now",
        }
    }
}

/// Who wrote a chat message: a person at a client, or another agent (a
/// manager's `send_message`, a fleet wake). Wire spelling `"human"` /
/// `"agent"`, absent is `"human"`. Claude stream stamps
/// `origin: {kind: "human"}` only on a human's `now` — an agent's `now` keeps
/// the priority but must not claim to be the user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageSender {
    #[default]
    Human,
    Agent,
}

/// Outcome of a `/message` submission. Keeping the policy here (rather than in
/// the HTTP handler) keeps the handler thin and lets the buffering behavior be
/// unit-tested without standing up axum.
#[derive(Debug, PartialEq, Eq)]
pub enum MessageOutcome {
    /// Accepted for delivery — the session is at the prompt (`Input`). The
    /// write happens via the guarded flush: immediately once the prompt has
    /// settled, and verified afterwards (see `schedule_pending_flush`).
    Sent,
    /// Held until the session reaches `Input` (was `Unknown`/`Responding`,
    /// or paused on `Approval`/`Question`), then flushed through the same
    /// guarded pipeline.
    Queued,
    /// Session has ended (`Stopped`) — there is no prompt to deliver to.
    Rejected(SessionMode),
    /// No session with this id.
    NoSession,
    /// Session exists but has no wrapper attached to receive input.
    NoWrapper,
    /// The wrapper's channel is closed (process gone).
    WrapperGone,
    /// The bounded PTY queue is full. Control operations use this outcome
    /// instead of evicting an already-accepted chat message.
    QueueFull,
}

impl SessionStore {
    /// Submit a chat message. Every live mode accepts it: at the prompt
    /// (`Input`) it goes through the guarded flush right away; in any other
    /// live mode (`Unknown`/`Responding`/`Approval`/`Question`) it is held and
    /// flushed when the session next reaches `Input`. Queuing during
    /// `Approval`/`Question` matters: typing into an open dialog would answer
    /// the dialog, not deliver the message — the old `Rejected` outcome pushed
    /// callers into exactly that raw-PTY fallback. Only a `Stopped` session
    /// rejects. See [`MessageOutcome`].
    pub fn submit_message(&self, session_id: &str, text: String) -> MessageOutcome {
        self.submit_message_with(session_id, text, Delivery::Steer)
    }

    /// [`Self::submit_message_with`] naming who wrote the message.
    pub fn submit_message_from(
        &self,
        session_id: &str,
        text: String,
        delivery: Delivery,
        sender: MessageSender,
    ) -> MessageOutcome {
        if let Some(engine) = self.engines.bound(session_id) {
            return engine.send_with(self, session_id, text, delivery, sender);
        }
        self.native_submit_message_from(session_id, text, delivery, sender)
    }

    /// [`Self::submit_message`] with an explicit [`Delivery`]. Only managed
    /// drivers that registered [`Self::register_managed_prompt`] see the
    /// delivery; PTY sessions and text-only drivers deliver normally.
    pub fn submit_message_with(
        &self,
        session_id: &str,
        text: String,
        delivery: Delivery,
    ) -> MessageOutcome {
        self.submit_message_from(session_id, text, delivery, MessageSender::Human)
    }

    pub(crate) fn native_submit_message(&self, session_id: &str, text: String) -> MessageOutcome {
        self.native_submit_message_with(session_id, text, Delivery::Steer)
    }

    pub(crate) fn native_submit_message_with(
        &self,
        session_id: &str,
        text: String,
        delivery: Delivery,
    ) -> MessageOutcome {
        self.native_submit_message_from(session_id, text, delivery, MessageSender::Human)
    }

    pub(crate) fn native_submit_message_from(
        &self,
        session_id: &str,
        text: String,
        delivery: Delivery,
        sender: MessageSender,
    ) -> MessageOutcome {
        self.native_submit_message_full(session_id, text, delivery, sender, None, Vec::new())
    }

    /// [`Self::submit_message_from`] with the uuid the driver must stamp on
    /// the message (see [`ManagedPrompt::uuid`]). Only delivery-aware managed
    /// drivers see it; every other path delivers exactly as without it.
    pub fn submit_message_tracked(
        &self,
        session_id: &str,
        text: String,
        delivery: Delivery,
        sender: MessageSender,
        uuid: Option<String>,
    ) -> MessageOutcome {
        self.submit_message_full(session_id, text, delivery, sender, uuid, Vec::new())
    }

    /// [`Self::submit_message_from`] carrying validated images
    /// ([`crate::session::images::load_all`]). A driver that takes images structurally
    /// receives them on its [`ManagedPrompt`]; a text-only driver, a PTY
    /// session and a non-native engine get `[Image: <path>]` markers ahead of
    /// the text instead.
    pub fn submit_message_images(
        &self,
        session_id: &str,
        text: String,
        delivery: Delivery,
        sender: MessageSender,
        images: Vec<crate::session::images::ImageInput>,
    ) -> MessageOutcome {
        self.submit_message_full(session_id, text, delivery, sender, None, images)
    }

    /// Both at once: the caller's uuid and validated images.
    pub fn submit_message_full(
        &self,
        session_id: &str,
        text: String,
        delivery: Delivery,
        sender: MessageSender,
        uuid: Option<String>,
        images: Vec<crate::session::images::ImageInput>,
    ) -> MessageOutcome {
        if let Some(engine) = self.engines.bound(session_id) {
            return engine.send_full(self, session_id, text, delivery, sender, uuid, images);
        }
        self.native_submit_message_full(session_id, text, delivery, sender, uuid, images)
    }

    /// How this session takes a message's images: inline (a Claude stream
    /// driver), as a daemon-owned copy (a Codex driver), or as markers
    /// (everything else — PTY, text-only drivers, engines without images).
    pub fn image_use(&self, session_id: &str) -> crate::session::images::ImageUse {
        use crate::session::images::ImageUse;
        if self
            .engines
            .bound(session_id)
            .is_some_and(|engine| !engine.takes_images())
        {
            return ImageUse::Markers;
        }
        if !matches!(
            self.managed_input(session_id),
            Some(ManagedInput::Prompt(_))
        ) {
            return ImageUse::Markers;
        }
        self.states.get(session_id).map_or(ImageUse::Markers, |s| {
            crate::providers::adapter::session_adapter(&s).image_use()
        })
    }

    pub(crate) fn native_submit_message_full(
        &self,
        session_id: &str,
        text: String,
        delivery: Delivery,
        sender: MessageSender,
        uuid: Option<String>,
        images: Vec<crate::session::images::ImageInput>,
    ) -> MessageOutcome {
        // Managed (adapter-driven) sessions forward the prompt to the provider's
        // own API via the driver task — no PTY, no Input-mode gating.
        //
        // The activity bump comes FIRST: the idle fence removes the input
        // channel only if the sequence it read is still current, so a message
        // either restarts the clock before the fence looks, or finds the
        // channel already gone. It is never delivered into a driver that is
        // about to be shut down for idleness.
        self.note_managed_activity(session_id);
        if let Some(tx) = self.managed_input(session_id) {
            // Before the driver has it: the mode it reports next must already
            // say that a new turn began. (A terminal agent's prompt hook does.)
            let steered = self.states.get_mut(session_id).and_then(|mut entry| {
                entry.note_message();
                // At the prompt, the turn it begins is what is published.
                crate::session::checkpoints::is_working(entry.mode).then(|| entry.clone())
            });
            if let Some(state) = steered {
                let _ = self.update_tx.send(SessionUpdate {
                    session_id: session_id.to_string(),
                    event: "Managed".to_string(),
                    state,
                });
            }
            let kept = crate::session::images::with_markers(text.clone(), &images);
            let uuid = self.keep_unsent(session_id, uuid, &kept);
            return if tx.send(text, delivery, sender, uuid.clone(), images) {
                MessageOutcome::Sent
            } else {
                self.drop_unsent(session_id, uuid.as_deref());
                MessageOutcome::WrapperGone
            };
        }
        // A terminal can only be told where the file is.
        let text = crate::session::images::with_markers(text, &images);
        let Some(mode) = self.states.get(session_id).map(|s| s.mode) else {
            return MessageOutcome::NoSession;
        };
        match mode {
            SessionMode::Stopped => MessageOutcome::Rejected(SessionMode::Stopped),
            SessionMode::Input => {
                if self.wrapper(session_id).is_none() {
                    return MessageOutcome::NoWrapper;
                }
                // Even at the prompt the send is routed through the scheduled
                // flush rather than written inline: the hook that announced
                // `Input` fires while the TUI is still closing the turn, so an
                // instant injection can have its Enter swallowed exactly like a
                // queued one. The flush settles FLUSH_DELAY_MS past the Input
                // transition (a no-op wait when the prompt has been idle) and
                // then verifies the submit took.
                if !self.enqueue_chat(session_id, text, uuid) {
                    return MessageOutcome::QueueFull;
                }
                self.schedule_pending_flush(session_id);
                MessageOutcome::Sent
            }
            _ => {
                if !self.enqueue_chat(session_id, text, uuid) {
                    return MessageOutcome::QueueFull;
                }
                // Guard the read-then-enqueue against a concurrent transition:
                // if `ingest` flipped the session to `Input` after our mode read
                // but before the enqueue, drain here. Both drains are atomic
                // (`mem::take` under the shard lock), so this and the `ingest`
                // flush can never double-send or lose the message.
                if self.states.get(session_id).map(|s| s.mode) == Some(SessionMode::Input) {
                    self.schedule_pending_flush(session_id);
                }
                MessageOutcome::Queued
            }
        }
    }

    /// Accept a Claude PTY compatibility command without routing it through a
    /// managed provider and without silently displacing an earlier message.
    /// The caller may persist its structural meaning only after this returns
    /// `Sent` or `Queued`.
    pub fn submit_pty_control_message(&self, session_id: &str, text: String) -> MessageOutcome {
        let Some(state) = self.states.get(session_id).map(|state| state.clone()) else {
            return MessageOutcome::NoSession;
        };
        if state.transport != Transport::Pty || self.is_managed(session_id) {
            return MessageOutcome::Rejected(state.mode);
        }
        if state.mode == SessionMode::Stopped {
            return MessageOutcome::Rejected(SessionMode::Stopped);
        }
        let Some(handle) = self.wrapper(session_id) else {
            return MessageOutcome::NoWrapper;
        };
        if handle.tx.is_closed() {
            return MessageOutcome::WrapperGone;
        }
        if !self.enqueue_pending_message(session_id, PendingMessage::pty_model_control(text)) {
            return MessageOutcome::QueueFull;
        }
        if state.mode == SessionMode::Input {
            self.schedule_pending_flush(session_id);
            MessageOutcome::Sent
        } else {
            if self.states.get(session_id).map(|state| state.mode) == Some(SessionMode::Input) {
                self.schedule_pending_flush(session_id);
            }
            MessageOutcome::Queued
        }
    }

    /// Queue a spawn's FIRST MESSAGE — the dispatch prompt that rode the spawn
    /// payload (`first_message`) instead of a separate `POST /message` after
    /// the id came back.
    ///
    /// Called from inside the spawn handlers, BEFORE they answer 200, which is
    /// the whole point. A caller that spawns and then sends is racing a session
    /// that is registered but not yet driven: `register_managed` marks the row
    /// `Input` with no wrapper attached, so a `POST /message` landing in that
    /// gap resolves to [`MessageOutcome::NoWrapper`] (HTTP 404) — the
    /// message is refused and the worker sits with no prompt. Enqueuing here
    /// happens-before the id is even visible to the caller, so there is no
    /// gap at all.
    ///
    /// Delivery differs by session kind and both routes already exist:
    ///   - PTY (`/sessions/spawn`): the existing cold-start ladder — the queue
    ///     is flushed on the first `Input` transition, settled and
    ///     submit-verified (`schedule_pending_flush`).
    ///   - managed (`/sessions/spawn-managed`): drained into the provider's
    ///     prompt channel by [`Self::register_managed_input`].
    ///
    /// Blank text is ignored, so an absent field and an empty one behave the
    /// same. If the child never launches, the row goes `Stopped` and
    /// `clear_pending_messages` drops the queue with it — the failure shows up
    /// as a stopped session, not as a live-looking card holding a lost prompt.
    ///
    /// `uuid` is the caller's own name for the message (a valid UUID), which
    /// a driver that stamps uuids writes on its provider frame.
    pub fn queue_first_message(&self, session_id: &str, text: &str, uuid: Option<String>) -> bool {
        if text.trim().is_empty() {
            return false;
        }
        let queued = self.enqueue_chat(session_id, text.to_string(), uuid);
        if queued {
            self.first_messages
                .insert(session_id.to_string(), text.to_string());
            // A terminal that was at its prompt before this has no transition
            // to come that would type it.
            let at_prompt = |state: SessionState| state.mode == SessionMode::Input;
            if self.wrapper(session_id).is_some() && self.get(session_id).is_some_and(at_prompt) {
                self.schedule_pending_flush(session_id);
            }
        }
        queued
    }

    /// The message a live session was spawned with. Read it where the
    /// conversation is still empty: the user already sent it, but a driver
    /// that is starting has not recorded it yet.
    pub fn first_message(&self, session_id: &str) -> Option<String> {
        self.first_messages
            .get(session_id)
            .map(|text| text.value().clone())
    }

    /// Write a message down before its sender is told that it was taken (see
    /// [`crate::session::unsent`]). Returns its uuid, if it has one.
    fn keep_unsent(&self, session_id: &str, uuid: Option<String>, text: &str) -> Option<String> {
        let way = self.unsent.of(session_id);
        way.add(uuid.clone(), text, || self.native_get(session_id))
            .or(uuid)
    }

    /// It was not taken after all.
    fn drop_unsent(&self, session_id: &str, uuid: Option<&str>) {
        if let Some(uuid) = uuid {
            self.unsent.of(session_id).got(uuid);
        }
    }

    /// Queue a chat message of the user's.
    fn enqueue_chat(&self, session_id: &str, text: String, uuid: Option<String>) -> bool {
        let uuid = self.keep_unsent(session_id, uuid, &text);
        let queued =
            self.enqueue_pending_message(session_id, PendingMessage::chat(text, uuid.clone()));
        if !queued {
            self.drop_unsent(session_id, uuid.as_deref());
        }
        queued
    }

    /// Queue again what an earlier engine still had to type into a terminal.
    pub(crate) fn queue_left(
        &self,
        session_id: &str,
        left: impl Iterator<Item = (String, String)>,
    ) {
        for (id, text) in left {
            self.enqueue_pending_message(session_id, PendingMessage::chat(text, Some(id)));
        }
        if self
            .native_get(session_id)
            .is_some_and(|state| state.mode == SessionMode::Input)
        {
            self.schedule_pending_flush(session_id);
        }
    }

    /// Enqueue one classified input without ever displacing an accepted model
    /// control. At capacity, either kind may replace the oldest ordinary chat;
    /// a queue containing only protected controls refuses the new input so the
    /// caller can surface that no acceptance (and therefore no persistence)
    /// occurred.
    pub(super) fn enqueue_pending_message(
        &self,
        session_id: &str,
        message: PendingMessage,
    ) -> bool {
        let mut q = self
            .pending_messages
            .entry(session_id.to_string())
            .or_default();
        if q.len() >= MAX_PENDING_MESSAGES {
            // Bound memory under a stuck session without silently losing an
            // accepted structural control. Its owner persisted the canonical
            // selection only after this enqueue succeeded, so later sends must
            // never split durable truth from what the CLI executes. Reclaim an
            // ordinary chat slot or refuse before the caller reports success.
            let Some(drop_index) = q.iter().position(|queued| !queued.is_protected()) else {
                tracing::warn!(
                    session_id,
                    "pending-message queue full of accepted PTY controls; refusing new input"
                );
                return false;
            };
            let dropped = q.remove(drop_index);
            if let Some(uuid) = &dropped.uuid {
                self.unsent.of(session_id).never_goes(uuid);
            }
            tracing::warn!(
                session_id,
                dropped = %dropped.text.chars().take(80).collect::<String>(),
                "pending-message queue full; dropping oldest"
            );
        }
        q.push(message);
        true
    }

    /// Bump the session's flush generation, invalidating any in-flight
    /// flush/verify task, and return the fresh value for a new task to carry.
    pub(super) fn bump_flush_epoch(&self, session_id: &str) -> u64 {
        let mut entry = self.flush_epochs.entry(session_id.to_string()).or_insert(0);
        *entry += 1;
        *entry
    }

    pub(super) fn flush_epoch_is(&self, session_id: &str, epoch: u64) -> bool {
        self.flush_epochs.get(session_id).map(|e| *e) == Some(epoch)
    }

    /// Whether the session's TUI has bracketed paste *explicitly* disabled.
    /// Unknown (never observed either toggle) does not gate — some transports
    /// attach mid-stream and would otherwise never flush.
    pub(super) fn paste_mode_off(&self, session_id: &str) -> bool {
        self.pty
            .paste_modes
            .get(session_id)
            .is_some_and(|t| t.enabled == Some(false))
    }

    pub(super) fn client_typed_since(&self, session_id: &str, when: tokio::time::Instant) -> bool {
        // `>=`, not `>`: input landing at the same instant as the flush is
        // exactly the ambiguity the guard exists for (and the paused test
        // clock only moves during sleeps, so simultaneous stamps are common).
        self.client_input_at
            .get(session_id)
            .is_some_and(|t| *t >= when)
    }

    /// Flush queued messages once the TUI is actually ready. The `Input`
    /// transition is announced by a hook, which Claude Code runs *before* its
    /// composer is back at the prompt — flushing synchronously there types the
    /// message into the box but the submitting Enter gets swallowed as mid-turn
    /// input, stranding the text in the TUI (seen when a GUI send raced a
    /// terminal-driven turn). So: settle until the mode has been `Input` for
    /// [`FLUSH_DELAY_MS`] (no wait when the prompt has been idle longer than
    /// that), re-check the session is still ready (if not, the next `Input`
    /// transition reschedules), flush, then verify the submit actually flipped
    /// the session to `Responding` — if it didn't, a bare CR submits whatever
    /// is sitting in the composer (a no-op on an empty prompt), retried up to
    /// [`SUBMIT_VERIFY_ATTEMPTS`] times.
    ///
    /// Each call bumps the session's flush epoch and the spawned task
    /// re-checks it at every step, so overlapping schedules (rapid sends,
    /// back-to-back `Input` transitions) collapse to a single live task and
    /// corrective CRs never stack.
    ///
    /// Outside a tokio runtime (unit tests drive the state machine
    /// synchronously) this degrades to the immediate flush.
    pub(super) fn schedule_pending_flush(&self, session_id: &str) {
        if self
            .pending_messages
            .get(session_id)
            .is_none_or(|q| q.is_empty())
        {
            return;
        }
        let epoch = self.bump_flush_epoch(session_id);
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            self.flush_pending_messages(session_id, None);
            return;
        };
        let store = self.clone();
        let sid = session_id.to_string();
        rt.spawn(async move {
            let settled = store
                .input_since
                .get(&sid)
                .map(|i| i.elapsed())
                .unwrap_or_default();
            let remaining =
                std::time::Duration::from_millis(FLUSH_DELAY_MS).saturating_sub(settled);
            if !remaining.is_zero() {
                tokio::time::sleep(remaining).await;
            }
            // Not superseded by a newer schedule (nor was the queue cleared),
            // and still ready: if not, the queue survives for the next transition.
            let is_ready = || {
                store.flush_epoch_is(&sid, epoch)
                    && store.states.get(&sid).map(|s| s.mode) == Some(SessionMode::Input)
            };
            if !is_ready() {
                return;
            }
            if store.paste_mode_off(&sid) {
                // The TUI has bracketed paste explicitly disabled (cold-start
                // trust/OAuth screens) — a paste now would land as literal
                // marker text. Hold; `record_output` reschedules on the enable
                // sequence.
                return;
            }
            store.draft_comes_back(&sid).await;
            if !is_ready() {
                return;
            }
            store.clear_put_back(&sid).await;
            if !is_ready() {
                return;
            }
            let look = store.look_at_composer(&sid).await;
            if !is_ready() {
                return;
            }
            let flushed_at = tokio::time::Instant::now();
            let (sent, draft) = store.flush_pending_messages(&sid, look);
            if sent.is_empty() {
                return;
            }
            if draft == Draft::Here {
                let (store, sid) = (store.clone(), sid.clone());
                tokio::spawn(async move { store.bring_draft_back(&sid, flushed_at).await });
            }
            // Slash commands (e.g. `/model opus`) can complete without a
            // UserPromptSubmit hook, so "still Input" is not evidence the Enter
            // was swallowed — and a corrective CR could activate whatever picker
            // the command opened. Only verify sends that must start a turn.
            if sent.iter().all(|t| t.trim_start().starts_with('/')) {
                // What waits behind a draft: no turn has to begin, so none has to
                // end either. Behind a `/clear` the next conversation begins.
                if draft != Draft::None
 && sent.iter().all(|t| t.trim() != "/clear") && is_ready() {
                    store.schedule_pending_flush(&sid);
                }
                return;
            }
            for _ in 0..SUBMIT_VERIFY_ATTEMPTS {
                tokio::time::sleep(std::time::Duration::from_millis(SUBMIT_VERIFY_DELAY_MS))
                    .await;
                if !store.flush_epoch_is(&sid, epoch) {
                    return;
                }
                if store.states.get(&sid).map(|s| s.mode) != Some(SessionMode::Input) {
                    return; // the submit took (UserPromptSubmit flipped the mode)
                }
                if store.client_typed_since(&sid, flushed_at) {
                    return; // someone typed raw bytes since the flush — the
                            // composer is no longer known-ours, a CR could
                            // submit their draft
                }
                if store.has_taken_message(&sid) {
                    return; // and was done with it in no time
                }
                if draft != Draft::None && !store.stands_before_draft(&sid).await {
                    // The draft is back, and an Enter would send it. A wrapped
                    // terminal may have no end of a turn that lets the next go.
                    store.schedule_pending_flush(&sid);
                    return;
                }
                // No UserPromptSubmit arrived — the Enter was swallowed and the
                // text is sitting in the composer. Submit it.
                let Some(handle) = store.wrapper(&sid) else { return };
                let _ = handle
                    .tx
                    .send(WrapperMessage::Input { bytes: B64.encode(b"\r") });
            }
            // Ladder exhausted with the session still at `Input` and no
            // client typing — the text is most likely stranded in the
            // composer. Loud log rather than a re-paste: re-sending the text
            // risks doubling it if a submit actually took but its hook was
            // lost, which is worse than a visible strand.
            tokio::time::sleep(std::time::Duration::from_millis(SUBMIT_VERIFY_DELAY_MS)).await;
            if store.flush_epoch_is(&sid, epoch)
                && store.states.get(&sid).map(|s| s.mode) == Some(SessionMode::Input)
                && !store.client_typed_since(&sid, flushed_at)
            {
                tracing::warn!(
                    session_id = %sid,
                    "chat send not confirmed after verify retries; text may be stranded in the composer"
                );
                store.schedule_pending_flush(&sid);
            }
        });
    }

    /// Drain and send queued messages in order, returning the texts that were
    /// actually written to the child (so the caller can decide whether the
    /// batch needs submit verification). Called via
    /// [`Self::schedule_pending_flush`] on the `Input` transition. No-op when
    /// the queue is empty.
    ///
    /// Claude drops what is typed while it clears its conversation: what is
    /// queued behind a `/clear` waits for the next one to begin.
    ///
    /// Behind a draft of a person's only the first one goes, and the draft is put
    /// aside for it: it comes back before the next one could be typed.
    pub(super) fn flush_pending_messages(
        &self,
        session_id: &str,
        look: Option<Look>,
    ) -> (Vec<String>, Draft) {
        let mut queued = self.take_queue(session_id);
        let draft = match queued.is_empty() {
            true => Draft::None,
            false => self.draft(session_id, look),
        };
        let clear = queued.iter().position(|next| next.text.trim() == "/clear");
        let last = if draft != Draft::None { Some(0) } else { clear };
        let waits = queued.split_off(last.map_or(queued.len(), |at| queued.len().min(at + 1)));
        if !waits.is_empty() {
            if let Some(mut queue) = self.pending_messages.get_mut(session_id) {
                queue.splice(0..0, waits);
            }
        }
        let way = self.unsent.of(session_id);
        let prompts = self
            .native_get(session_id)
            .map_or(0, |state| state.user_prompts);
        let mut sent = Vec::with_capacity(queued.len());
        for PendingMessage { text, uuid, .. } in queued {
            if let Some(uuid) = &uuid {
                way.type_in(uuid, &text, prompts);
            }
            if self.send_message_now(session_id, text.clone(), draft) == MessageOutcome::Sent {
                sent.push(text);
            } else if let Some(uuid) = &uuid {
                way.take_back(uuid);
            }
        }
        (sent, draft)
    }

    /// Atomically drain the queue (`mem::take` under the shard lock), leaving
    /// delivery to the caller. The PTY flush writes the batch to the child;
    /// `register_managed_input` pushes it down the provider's prompt channel.
    /// Atomicity is what lets the two drains coexist without ever double-sending.
    fn take_queue(&self, session_id: &str) -> Vec<PendingMessage> {
        let queue = self.pending_messages.get_mut(session_id);
        queue.map_or_else(Vec::new, |mut queue| std::mem::take(&mut *queue))
    }

    /// [`Self::take_queue`], each message with its frame uuid.
    pub(super) fn take_pending_prompts(&self, session_id: &str) -> Vec<(String, Option<String>)> {
        let queued = self.take_queue(session_id).into_iter();
        queued.map(|message| (message.text, message.uuid)).collect()
    }

    pub(super) fn clear_pending_messages(&self, session_id: &str) {
        self.pending_messages.remove(session_id);
        self.first_messages.remove(session_id);
        // Abort any in-flight flush/verify task — its corrective CR must not
        // fire on whatever state the session is in now.
        self.bump_flush_epoch(session_id);
    }

    /// Encode a chat line — appending the `\r` that Claude Code's input field
    /// treats as submit — and write it to the child as a single atomic input
    /// frame, so the submit can't race a mid-flight redraw and get dropped.
    pub(super) fn send_message_now(
        &self,
        session_id: &str,
        text: String,
        draft: Draft,
    ) -> MessageOutcome {
        let Some(handle) = self.wrapper(session_id) else {
            return MessageOutcome::NoWrapper;
        };
        // Inject the prompt as a *bracketed paste* followed by a separate Enter.
        // Writing raw `text\r` as one burst makes the TUI fold the trailing CR
        // into the "paste" (a newline in the composer) instead of submitting — you
        // get the text plus a stray unsubmitted newline. Bracketed paste
        // (ESC[200~ … ESC[201~) delivers the whole text as one paste event; the CR
        // *after* the end marker is a real Enter that submits. Typed input already
        // works because each keystroke arrives as its own event. Any trailing
        // CR/LF in `text` is stripped so it doesn't add an extra blank line inside
        // the paste.
        let body = text.trim_end_matches(['\r', '\n']);
        let mut bytes = Vec::with_capacity(body.len() + 8);
        bytes.extend_from_slice(b"\x1b[200~");
        bytes.extend_from_slice(body.as_bytes());
        bytes.extend_from_slice(b"\x1b[201~\r");
        match self.write_message(session_id, &handle, body, &bytes, draft) {
            true => MessageOutcome::Sent,
            false => MessageOutcome::WrapperGone,
        }
    }
}
