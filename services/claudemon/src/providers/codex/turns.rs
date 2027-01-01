//! Turn tracking, steering, held sends and the history controls
//! (compact/rewind) that ride the running turn.

use std::collections::{HashMap, VecDeque};

use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::*;
use crate::providers::AgentUpdate;
use crate::session::conversation::{CodexTurns, ConversationItem};
use crate::session::store::{ManagedSessionControl, SessionControlAction};
use crate::session::unsent::OnTheWay;
use crate::session::Delivery;

/// The in-flight turn's id. `turn/interrupt` requires it alongside the thread
/// id (checked against `codex app-server generate-json-schema`, 0.159): a bare
/// `{threadId}` is rejected as invalid params, so Stop silently did nothing.
/// An interrupt requested between our `turn/start` and the turn's id arriving
/// is held and sent the moment the id is known; one requested while no turn is
/// running or starting is dropped rather than aimed at a future turn.
#[derive(Debug, Default)]
pub(super) struct TurnTracker {
    pub(super) active: Option<String>,
    /// A `turn/start` of ours has not yet produced a turn id.
    pub(super) starting: bool,
    pub(super) interrupt_wanted: bool,
    /// Last finished turn, so a late `turn/start` response cannot revive it.
    pub(super) finished: Option<String>,
    /// When our thread last showed turn activity (any `turn/*` or `item/*`
    /// notification). Bounds how long a message may wait on a turn that may
    /// have ended unseen — see [`TurnInput::watchdog`].
    pub(super) last_activity: Option<std::time::Instant>,
    /// The chat was brought up to the rollout in the middle of this turn: its
    /// calls may be told of again. Those of the next are new, whatever their
    /// ids: a model may count from `call_0` in every turn.
    pub(super) told_by_rollout: bool,
}

impl TurnTracker {
    pub(super) fn sent_turn(&mut self) {
        self.starting = true;
    }

    /// Our `turn/start` was rejected: no turn is coming, so a held interrupt
    /// has nothing to land on.
    pub(super) fn start_failed(&mut self) {
        self.starting = false;
        self.interrupt_wanted = false;
    }

    /// Stop believing a turn is running or starting: the server said there is
    /// none, or it has been silent too long to trust a turn we never saw end.
    pub(super) fn forget(&mut self) {
        if let Some(id) = self.active.take() {
            self.finished = Some(id);
        }
        self.told_by_rollout = false;
        self.starting = false;
        self.interrupt_wanted = false;
    }

    pub(super) fn running(&self) -> bool {
        self.active.is_some() || self.starting
    }

    /// Fold one app-server message. Returns a held interrupt's turn id once
    /// that turn is known. A notification naming ANOTHER thread (a sub-agent's
    /// turn) is ignored: its turns are not ours to steer or interrupt.
    pub(super) fn observe(&mut self, value: &Value, thread_id: Option<&str>) -> Option<String> {
        let method = value.get("method").and_then(Value::as_str);
        let theirs = value.pointer("/params/threadId").and_then(Value::as_str);
        if matches!((thread_id, theirs), (Some(ours), Some(theirs)) if ours != theirs) {
            return None;
        }
        if method.is_some_and(|m| m.starts_with("turn/") || m.starts_with("item/")) {
            self.last_activity = Some(std::time::Instant::now());
        }
        let turn_id = |v: Option<&Value>| {
            v.and_then(|v| v.get("turn"))
                .and_then(|t| t.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        match method {
            Some("turn/started") => {
                let id = turn_id(value.get("params"))?;
                self.started(id)
            }
            // A thread runs one turn at a time, so ANY of our thread's turns
            // ending means nothing of ours is running — even when its id is
            // not the one we were tracking (we missed that one's end).
            Some("turn/completed" | "turn/failed") => {
                let id = turn_id(value.get("params"))
                    .or_else(|| {
                        value
                            .pointer("/params/turnId")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .or_else(|| self.active.clone());
                self.active = None;
                self.told_by_rollout = false;
                self.finished = id;
                self.starting = false;
                self.interrupt_wanted = false;
                None
            }
            None if value.get("result").is_some() => {
                let id = turn_id(value.get("result"))?;
                if self.finished.as_deref() == Some(id.as_str()) || self.active.is_some() {
                    return None;
                }
                self.started(id)
            }
            _ => None,
        }
    }

    pub(super) fn started(&mut self, id: String) -> Option<String> {
        self.starting = false;
        // The end of the one before was not heard of.
        self.told_by_rollout &= self.active.as_ref().is_none_or(|active| *active == id);
        self.active = Some(id.clone());
        std::mem::take(&mut self.interrupt_wanted).then_some(id)
    }

    /// The turn to interrupt now, or `None` (held until the starting turn's id
    /// arrives, or dropped when nothing is running).
    pub(super) fn request_interrupt(&mut self) -> Option<String> {
        if let Some(id) = &self.active {
            return Some(id.clone());
        }
        self.interrupt_wanted = self.starting;
        None
    }
}

/// What the user sent, and the id it has in the chat. Codex is given that
/// (`clientUserMessageId`), names it on the message it makes of this, and keeps
/// it in the rollout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Prompt {
    pub(super) uuid: String,
    pub(super) text: String,
}

impl From<&str> for Prompt {
    fn from(text: &str) -> Self {
        Self {
            uuid: uuid::Uuid::new_v4().to_string(),
            text: text.to_owned(),
        }
    }
}

impl Prompt {
    /// A message that was given a name when it was taken from the user.
    pub(super) fn of(uuid: Option<String>, text: &str) -> Self {
        let prompt = Self::from(text);
        Self {
            uuid: uuid.unwrap_or(prompt.uuid),
            ..prompt
        }
    }

    /// The message as the chat shows it.
    pub(super) fn echo(&self) -> ConversationItem {
        ConversationItem::UserMessage {
            text: self.text.clone(),
            uuid: Some(self.uuid.clone()),
            receipt_uuid: None,
            message_id: None,
            timestamp: crate::providers::updates::now_rfc3339(),
        }
    }
}

/// One of our own requests awaiting its response, so a JSON-RPC error to it is
/// surfaced — or, for a steer, recovered — instead of silently dropped.
#[derive(Debug)]
pub(super) enum Inflight {
    /// Carries the model/effort switch the turn took with it, if any.
    TurnStart {
        /// The uuid of the message it starts with.
        message: String,
        access: LevelSent,
        switch: Option<crate::session::ModelSwitch>,
    },
    Steer {
        prompt: Prompt,
        /// Attached uploads (`localImage` items), re-sent with a refused steer.
        images: Vec<crate::session::images::ImageInput>,
        expected: String,
        attempts: u8,
        since: std::time::Instant,
    },
    ModelSwitch,
    /// The live access level, ahead of the next `turn/start`.
    Access(LevelSent),
    Interrupt,
}

/// A user message waiting for a turn that can take it.
#[derive(Debug)]
pub(super) struct Held {
    pub(super) prompt: Prompt,
    /// Uploads to send as `localImage` items ahead of the text.
    pub(super) images: Vec<crate::session::images::ImageInput>,
    /// Deliver only once no turn is running (`turn/start`), never as a steer:
    /// a `delivery: "now"` send waiting out its interrupt, or a steer the
    /// running turn refused as not steerable (a review or compaction turn).
    pub(super) after_turn: bool,
    pub(super) attempts: u8,
    /// When it began waiting, for [`TurnInput::watchdog`].
    pub(super) since: std::time::Instant,
}

/// A refused steer is retried against whatever turn is running at most this
/// many times; after that it goes out as a `turn/start`, which codex 0.159
/// itself starts OR steers (`start_or_steer_turn`) depending on whether a turn
/// is running — so it lands either way.
pub(super) const MAX_STEER_ATTEMPTS: u8 = 3;

/// How long a held message may wait on a turn that shows no sign of life
/// before it is sent as a `turn/start` anyway. A turn we never saw end (a
/// missed `turn/completed`) would otherwise hold it forever. Generous, because
/// a long silent tool call is a legitimate quiet turn — and a `turn/start`
/// into a turn that IS still running steers it rather than racing it.
pub(super) const STALLED_TURN: std::time::Duration = std::time::Duration::from_secs(60);

/// How many sends / turns [`HistoryControls`] remembers.
pub(super) const HISTORY_KEPT: usize = 256;

/// What the conversation-history controls (`thread/compact/start`,
/// `thread/revert`, a fork point) need to know about this thread: which turn
/// each of our user messages landed in, and the order turns started in.
///
/// A user message is named by the uuid on its conversation echo. Codex names
/// the turn only later, on the `userMessage` item it creates for the input
/// (`item/started {turnId, item: {type: "userMessage", clientId, content}}`),
/// so sends wait in `expected` until an item with their id claims them, or in a
/// Codex before 0.142, which names none, the same text, oldest first. What was
/// before this driver is learned from the rollout when it is asked about
/// ([`Self::learn`]).
#[derive(Debug, Default)]
pub(super) struct HistoryControls {
    pub(super) way: OnTheWay,
    /// (echo uuid, text as sent), oldest first.
    pub(super) expected: VecDeque<(String, String)>,
    /// (echo uuid, turn id), oldest first.
    pub(super) user_turns: VecDeque<(String, String)>,
    /// Turn ids in start order.
    pub(super) turns: VecDeque<String>,
    /// Codex `userMessage` item ids that already claimed a send.
    pub(super) claimed: VecDeque<String>,
    /// Our control requests awaiting their JSON-RPC response, by request id.
    pub(super) waiting: HashMap<u64, ControlWait>,
}

#[derive(Debug)]
pub(super) enum ControlWait {
    Compact(tokio::sync::oneshot::Sender<Result<Value, String>>),
    Revert {
        reply: tokio::sync::oneshot::Sender<Result<Value, String>>,
        /// The first turn the revert drops.
        turn: String,
        /// The first user message the revert drops, when known: the retained
        /// conversation is cut there once codex confirms.
        from_user: Option<String>,
    },
}

pub(super) fn bounded_push<T>(queue: &mut VecDeque<T>, value: T) {
    if queue.len() == HISTORY_KEPT {
        queue.pop_front();
    }
    queue.push_back(value);
}

impl HistoryControls {
    pub(super) fn expect(&mut self, sent: Prompt) {
        bounded_push(&mut self.expected, (sent.uuid, sent.text));
    }

    /// Whether `action` is about a message or turn not heard of here, or asks
    /// what comes before the first turn that was.
    pub(super) fn is_new(&self, action: &SessionControlAction) -> bool {
        match action {
            SessionControlAction::ForkPoint { user_message_id } => self
                .turn_of(user_message_id)
                .is_none_or(|turn| self.turns.front().is_some_and(|first| first == turn)),
            SessionControlAction::Revert {
                user_message_id: Some(uuid),
                before_turn_id: None,
            } => self.turn_of(uuid).is_none(),
            _ => false,
        }
    }

    /// Take in the turns the thread's rollout has.
    pub(super) fn learn(&mut self, known: CodexTurns) {
        let live = std::mem::take(&mut self.turns);
        self.turns.extend(known.turns);
        for turn in live {
            if !self.turns.contains(&turn) {
                self.turns.push_back(turn);
            }
        }
        for (uuid, turn) in known.sent.into_iter().rev() {
            if self.turn_of(&uuid).is_none() {
                self.user_turns.push_front((uuid, turn));
            }
        }
    }

    /// Learn turns and user-message placement from one notification. Returns
    /// a user's message that was not sent from here, by its id.
    pub(super) fn observe(&mut self, method: &str, params: &Value) -> Option<Prompt> {
        match method {
            "turn/started" => {
                if let Some(turn) = params.pointer("/turn/id").and_then(Value::as_str) {
                    if self.turns.back().map(String::as_str) != Some(turn) {
                        bounded_push(&mut self.turns, turn.to_string());
                    }
                }
            }
            "item/started" | "item/completed" => {
                let item = params.get("item").unwrap_or(&Value::Null);
                if item.get("type").and_then(Value::as_str) != Some("userMessage") {
                    return None;
                }
                let turn = params.get("turnId").and_then(Value::as_str)?;
                // One codex item claims ONE send, once: `item/started` claims
                // it, and the same item's `item/completed` only stands in when
                // the start was missed. Claiming on both let one item take two
                // identical sends and misplace every later one.
                let item_id = item.get("id").and_then(Value::as_str).unwrap_or_default();
                if !item_id.is_empty() {
                    if self.claimed.iter().any(|seen| seen == item_id) {
                        return None;
                    }
                    bounded_push(&mut self.claimed, item_id.to_string());
                }
                let text = item
                    .get("content")
                    .and_then(Value::as_array)
                    .map(|parts| {
                        parts
                            .iter()
                            .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
                            .filter_map(|p| p.get("text").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                let client_id = item.get("clientId").and_then(Value::as_str);
                let sent = self.expected.iter().position(|(uuid, sent)| {
                    client_id.map_or(*sent == text, |client_id| client_id == uuid)
                });
                let ours = sent.and_then(|at| self.expected.remove(at));
                if let Some((uuid, _)) = &ours {
                    self.way.got(uuid);
                }
                let is_ours = ours.is_some();
                let uuid = ours.map_or(client_id.unwrap_or(item_id).to_owned(), |(uuid, _)| uuid);
                if uuid.is_empty() {
                    return None;
                }
                bounded_push(&mut self.user_turns, (uuid.clone(), turn.to_string()));
                // Only pictures were sent.
                let text = if text.trim().is_empty() {
                    "[Image]".into()
                } else {
                    text
                };
                return (!is_ours).then_some(Prompt { uuid, text });
            }
            _ => {}
        }
        None
    }

    pub(super) fn turn_of(&self, user_message_id: &str) -> Option<&str> {
        self.user_turns
            .iter()
            .find(|(uuid, _)| uuid == user_message_id)
            .map(|(_, turn)| turn.as_str())
    }

    /// The first of our user messages that landed in `turn`.
    pub(super) fn first_user_in(&self, turn: &str) -> Option<&str> {
        self.user_turns
            .iter()
            .find(|(_, t)| t == turn)
            .map(|(uuid, _)| uuid.as_str())
    }

    /// The fork point for "continue from before this user message": the turn
    /// before the message's turn, which `thread/fork` keeps through
    /// (`lastTurnId`, inclusive).
    pub(super) fn fork_point(&self, user_message_id: &str) -> Result<Value, String> {
        let turn = self.turn_of(user_message_id).ok_or_else(|| {
            "that message's turn is unknown to this session (it has not started yet)".to_string()
        })?;
        let at = self
            .turns
            .iter()
            .position(|t| t == turn)
            .ok_or_else(|| "that message's turn is unknown to this session".to_string())?;
        match at.checked_sub(1).and_then(|i| self.turns.get(i)) {
            // A turn goes as a whole: with what was sent into it before.
            Some(previous) => Ok(json!({
                "lastTurnId": previous,
                "before": self.first_user_in(turn),
            })),
            None => Err("nothing comes before that message: start a fresh session instead".into()),
        }
    }

    /// Carry out one control. Requests go out with ids from the shared
    /// counter; their answers come back through [`Self::settle`].
    pub(super) fn act(
        &mut self,
        control: ManagedSessionControl,
        thread_id: Option<&str>,
        out_tx: &mpsc::UnboundedSender<Value>,
        req_id: &mut u64,
    ) {
        let ManagedSessionControl { action, reply } = control;
        if let SessionControlAction::RewindFiles { .. } = action {
            let _ = reply.send(Err(
                "Codex does not checkpoint files; sessions.revert drops turns from the thread but leaves files as they are".into(),
            ));
            return;
        }
        if let SessionControlAction::ForkPoint { user_message_id } = &action {
            let _ = reply.send(self.fork_point(user_message_id));
            return;
        }
        if let SessionControlAction::LaunchConfig = action {
            let _ = reply.send(Err(
                "only a Claude stream session can be asked through a fork".into(),
            ));
            return;
        }
        let Some(thread) = thread_id else {
            let _ = reply.send(Err("the codex thread is not open yet".into()));
            return;
        };
        match action {
            SessionControlAction::Compact { .. } => {
                *req_id += 1;
                self.waiting.insert(*req_id, ControlWait::Compact(reply));
                let _ = out_tx.send(json!({
                    "jsonrpc": "2.0", "id": *req_id, "method": "thread/compact/start",
                    "params": { "threadId": thread }
                }));
            }
            SessionControlAction::Revert {
                user_message_id,
                before_turn_id,
            } => {
                let turn = match (&before_turn_id, &user_message_id) {
                    (Some(turn), _) => Some(turn.clone()),
                    (None, Some(uuid)) => self.turn_of(uuid).map(str::to_owned),
                    (None, None) => None,
                };
                let Some(turn) = turn else {
                    let _ = reply.send(Err(
                        "that message's turn is unknown to this session (it has not started yet); name the turn with beforeTurnId".into(),
                    ));
                    return;
                };
                let from_user = self
                    .first_user_in(&turn)
                    .map(str::to_owned)
                    .or(user_message_id);
                *req_id += 1;
                self.waiting.insert(
                    *req_id,
                    ControlWait::Revert {
                        reply,
                        turn: turn.clone(),
                        from_user,
                    },
                );
                let _ = out_tx.send(json!({
                    "jsonrpc": "2.0", "id": *req_id, "method": "thread/revert",
                    "params": { "threadId": thread, "beforeTurnId": turn }
                }));
            }
            SessionControlAction::RewindFiles { .. }
            | SessionControlAction::ForkPoint { .. }
            | SessionControlAction::LaunchConfig => {}
        }
    }

    /// If `value` answers one of our control requests, settle it and return
    /// the user message the conversation should now be cut before (a
    /// successful revert). `None` = not ours, or nothing to cut.
    pub(super) fn settle(&mut self, value: &Value) -> Option<Option<String>> {
        if value.get("method").is_some() {
            return None;
        }
        let id = value.get("id").and_then(Value::as_u64)?;
        let wait = self.waiting.remove(&id)?;
        let outcome = match value.get("error") {
            Some(err) => Err(err
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| err.to_string())),
            None => Ok(value.get("result").cloned().unwrap_or_else(|| json!({}))),
        };
        Some(match wait {
            ControlWait::Compact(reply) => {
                let _ = reply.send(outcome);
                None
            }
            ControlWait::Revert {
                reply,
                turn,
                from_user,
            } => {
                let reverted = outcome.is_ok();
                let _ = reply.send(outcome);
                if !reverted {
                    return Some(None);
                }
                // The dropped turns are gone from the thread: forget them.
                if let Some(at) = self.turns.iter().position(|t| *t == turn) {
                    let dropped: Vec<String> = self.turns.drain(at..).collect();
                    self.user_turns.retain(|(_, t)| !dropped.contains(t));
                }
                from_user
            }
        })
    }
}

/// How user messages reach the thread: `turn/start` when nothing is running,
/// `turn/steer` (naming the running turn) when something is.
///
/// A second `turn/start` while a turn runs is what this replaced. Steering is
/// codex's own mid-turn input (what its TUI does when you type while it
/// works), and it needs the running turn's id — so a message sent between our
/// `turn/start` and that id arriving is held, and steered in the moment the id
/// is known.
///
/// Order is the send order, always: only ONE steer is ever unacknowledged, and
/// later messages wait behind it. A refused steer (the turn just ended,
/// another replaced it, or it is not steerable) goes back to the front and is
/// re-delivered by [`Self::pump`] before anything sent after it. Nothing is
/// dropped and nothing waits forever ([`Self::watchdog`]).
#[derive(Debug, Default)]
pub(super) struct TurnInput {
    /// This session's messages that Codex may not have yet.
    pub(super) way: OnTheWay,
    pub(super) turns: TurnTracker,
    pub(super) inflight: HashMap<u64, Inflight>,
    pub(super) held: VecDeque<Held>,
    /// Images already handed to codex (`localImage` copies the daemon owns),
    /// deleted once the turn that read them ends ([`Self::reap_images`]).
    pub(super) sent_images: Vec<crate::session::images::ImageInput>,
    /// The latest `skills/list` asked for; an older answer is stale.
    pub(super) skills_asked: u64,
    /// Codex takes `thread/settings/update` from this client: it is part of
    /// the experimental API, so only from a session that opted in.
    pub(super) settings_update: bool,
    /// A model/effort switch the next `turn/start` carries, on a session
    /// without `settings_update`.
    pub(super) next_switch: Option<crate::session::ModelSwitch>,
}

/// The access level one request states, until codex answers it.
#[derive(Debug)]
pub(super) struct LevelSent {
    live: std::sync::Arc<crate::session::codex_access::LiveCodexAccess>,
    level: workspacer_kernel::CodexAccess,
}

impl LevelSent {
    fn now(policy: &TurnPolicy) -> Self {
        policy.access.telling();
        Self {
            live: policy.access.clone(),
            level: policy.access.get(),
        }
    }

    fn took(&self) {
        self.live.answered(Some(self.level));
    }

    fn refused(&self) {
        self.live.answered(None);
    }
}

impl TurnInput {
    pub(super) fn track(&mut self, id: u64, request: Inflight) {
        self.inflight.insert(id, request);
    }

    /// Tell the thread the live access level now, ahead of the next
    /// `turn/start`.
    pub(super) fn send_access(
        &mut self,
        out_tx: &mpsc::UnboundedSender<Value>,
        req_id: &mut u64,
        thread_id: &str,
        policy: &TurnPolicy,
    ) {
        if let Some(request) = access_update_request(*req_id + 1, thread_id, policy) {
            *req_id += 1;
            self.track(*req_id, Inflight::Access(LevelSent::now(policy)));
            let _ = out_tx.send(request);
        }
    }

    /// Delete the daemon's image copies codex has read: those sent with a
    /// turn that has now ended, unless a refused steer still carries them.
    pub(super) fn reap_images(&mut self) {
        let pending: Vec<&std::path::Path> = self
            .held
            .iter()
            .flat_map(|held| held.images.iter())
            .chain(self.inflight.values().flat_map(|request| match request {
                Inflight::Steer { images, .. } => images.as_slice(),
                _ => &[],
            }))
            .map(|image| image.path.as_path())
            .collect();
        let (keep, done): (Vec<_>, Vec<_>) = std::mem::take(&mut self.sent_images)
            .into_iter()
            .partition(|image| pending.contains(&image.path.as_path()));
        crate::session::images::discard(&done);
        self.sent_images = keep;
    }

    /// The session is over: delete every image copy it still owns.
    pub(super) fn discard_images(&mut self) {
        crate::session::images::discard(&self.sent_images);
        self.sent_images.clear();
        for held in &self.held {
            crate::session::images::discard(&held.images);
        }
        for request in self.inflight.values() {
            if let Inflight::Steer { images, .. } = request {
                crate::session::images::discard(images);
            }
        }
    }

    /// Ask for the skills the composer offers, under a fresh id; only the
    /// answer to the latest ask is applied.
    pub(super) fn ask_skills(&mut self, out_tx: &mpsc::UnboundedSender<Value>, force_reload: bool) {
        self.skills_asked += 1;
        let _ = out_tx.send(crate::session::slash_commands::codex_skills_request(
            self.skills_asked,
            force_reload,
        ));
    }

    pub(super) fn steer_pending(&self) -> bool {
        self.inflight
            .values()
            .any(|r| matches!(r, Inflight::Steer { .. }))
    }

    /// Accept a user message for `thread_id`. `Delivery::Now` interrupts the
    /// running (or starting) turn and holds the message for the next one.
    pub(super) fn submit(
        &mut self,
        out_tx: &mpsc::UnboundedSender<Value>,
        req_id: &mut u64,
        thread_id: &str,
        prompt: Prompt,
        delivery: Delivery,
        policy: &TurnPolicy,
    ) {
        self.submit_images(
            out_tx,
            req_id,
            thread_id,
            prompt,
            Vec::new(),
            delivery,
            policy,
        );
    }

    /// [`Self::submit`] with attached uploads, delivered as `localImage`
    /// input items on whichever `turn/start` or `turn/steer` carries it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn submit_images(
        &mut self,
        out_tx: &mpsc::UnboundedSender<Value>,
        req_id: &mut u64,
        thread_id: &str,
        prompt: Prompt,
        images: Vec<crate::session::images::ImageInput>,
        delivery: Delivery,
        policy: &TurnPolicy,
    ) {
        let after_turn = delivery == Delivery::Now && {
            if let Some(turn) = self.turns.request_interrupt() {
                self.send_interrupt(out_tx, req_id, thread_id, &turn);
            }
            self.turns.running()
        };
        self.held.push_back(Held {
            prompt,
            images,
            after_turn,
            attempts: 0,
            since: std::time::Instant::now(),
        });
        self.pump(out_tx, req_id, thread_id, policy);
    }

    pub(super) fn send_interrupt(
        &mut self,
        out_tx: &mpsc::UnboundedSender<Value>,
        req_id: &mut u64,
        thread_id: &str,
        turn_id: &str,
    ) {
        *req_id += 1;
        self.track(*req_id, Inflight::Interrupt);
        let _ = out_tx.send(turn_interrupt_request(*req_id, thread_id, turn_id));
    }

    pub(super) fn start(
        &mut self,
        out_tx: &mpsc::UnboundedSender<Value>,
        req_id: &mut u64,
        thread_id: &str,
        held: Held,
        policy: &TurnPolicy,
    ) {
        self.turns.sent_turn();
        *req_id += 1;
        let switch = self.next_switch.take();
        send_turn(
            out_tx,
            *req_id,
            thread_id,
            &held.prompt,
            &held.images,
            policy,
            switch.as_ref(),
        );
        let access = LevelSent::now(policy);
        let message = held.prompt.uuid;
        let start = Inflight::TurnStart {
            message,
            access,
            switch,
        };
        self.track(*req_id, start);
        self.sent_images.extend(held.images.iter().cloned());
        // Whatever waited for a turn to end now joins the new one.
        for rest in &mut self.held {
            rest.after_turn = false;
        }
    }

    /// Deliver the FRONT message if the turn state allows: steer it into a
    /// running turn (then wait for that steer's answer before the next), or
    /// start a turn with it when nothing is running or starting. A message
    /// held for after the turn blocks the ones behind it, so order is kept.
    pub(super) fn pump(
        &mut self,
        out_tx: &mpsc::UnboundedSender<Value>,
        req_id: &mut u64,
        thread_id: &str,
        policy: &TurnPolicy,
    ) {
        if self.steer_pending() {
            return;
        }
        let Some(front) = self.held.front() else {
            return;
        };
        if front.attempts >= MAX_STEER_ATTEMPTS && !self.turns.starting {
            if let Some(held) = self.held.pop_front() {
                self.start(out_tx, req_id, thread_id, held, policy);
            }
            return;
        }
        if let Some(turn) = self.turns.active.clone() {
            if front.after_turn {
                return;
            }
            let Some(held) = self.held.pop_front() else {
                return;
            };
            *req_id += 1;
            let _ = out_tx.send(turn_steer_request_with(
                *req_id,
                thread_id,
                &turn,
                &held.prompt,
                &held.images,
            ));
            self.sent_images.extend(held.images.iter().cloned());
            self.track(
                *req_id,
                Inflight::Steer {
                    prompt: held.prompt,
                    images: held.images,
                    expected: turn,
                    attempts: held.attempts + 1,
                    since: held.since,
                },
            );
        } else if !self.turns.starting {
            if let Some(held) = self.held.pop_front() {
                self.start(out_tx, req_id, thread_id, held, policy);
            }
        }
    }

    /// Never hold a message forever. When the front message has waited
    /// [`STALLED_TURN`] with no sign of the turn it waits on, stop trusting
    /// that turn and send it as a `turn/start` (codex starts or steers).
    /// Returns whether it acted.
    pub(super) fn watchdog(
        &mut self,
        now: std::time::Instant,
        out_tx: &mpsc::UnboundedSender<Value>,
        req_id: &mut u64,
        thread_id: &str,
        policy: &TurnPolicy,
    ) -> bool {
        let Some(front) = self.held.front() else {
            return false;
        };
        if self.steer_pending() {
            return false;
        }
        let quiet_since = self
            .turns
            .last_activity
            .map_or(front.since, |at| at.max(front.since));
        if now.saturating_duration_since(quiet_since) < STALLED_TURN {
            return false;
        }
        tracing::warn!(turn = ?self.turns.active, "codex: a message waited on a silent turn — sending it as a new turn");
        self.turns.forget();
        for held in &mut self.held {
            held.after_turn = false;
        }
        self.pump(out_tx, req_id, thread_id, policy);
        true
    }

    /// Fold the response to one of OUR requests. `None` when the id is not one
    /// this tracks; otherwise the updates to apply (empty on success).
    pub(super) fn on_response(
        &mut self,
        id: u64,
        value: &Value,
        session_id: &str,
    ) -> Option<Vec<AgentUpdate>> {
        let request = self.inflight.remove(&id)?;
        let Some(err) = value.get("error") else {
            if let Inflight::TurnStart { access, .. } | Inflight::Access(access) = &request {
                access.took();
            }
            // The turn took its switch: codex now runs what was asked for.
            return Some(match request {
                Inflight::TurnStart {
                    switch: Some(switch),
                    ..
                } => switched(&switch),
                _ => Vec::new(),
            });
        };
        let msg = error_message(Some(err)).unwrap_or_else(|| err.to_string());
        Some(match request {
            Inflight::TurnStart {
                message,
                switch,
                access,
            } => {
                // The chat says that it failed.
                self.way.got(&message);
                access.refused();
                tracing::warn!(session = %session_id, error = %err, "codex turn/start failed");
                // Not applied, so the next turn asks again; a switch made
                // since then wins over it.
                if let Some(mut switch) = switch {
                    if let Some(newer) = self.next_switch.take() {
                        switch.model = newer.model.or(switch.model);
                        switch.effort = newer.effort.or(switch.effort);
                    }
                    self.next_switch = Some(switch);
                }
                self.turns.start_failed();
                // Its resume was refused: the files of the thread, or of the one
                // it was forked from, are gone.
                let mut updates = vec![AgentUpdate::Error(
                    if msg.starts_with("thread not found") {
                        "Codex no longer has this conversation. Hand it off to go on with it in a new session.".into()
                    } else {
                        format!("codex turn/start failed: {msg}")
                    },
                )];
                // No turn is running, so nothing will ever send `Idle`.
                if self.turns.active.is_none() {
                    updates.push(AgentUpdate::Idle);
                }
                updates
            }
            Inflight::Steer {
                prompt,
                images,
                expected,
                attempts,
                since,
            } => {
                // Not an error the user needs to see: the message is
                // re-delivered, never lost.
                tracing::info!(session = %session_id, error = %err, "codex turn/steer refused — re-delivering");
                let not_steerable = err
                    .pointer("/data/codexErrorInfo/activeTurnNotSteerable")
                    .is_some();
                let after_turn = if not_steerable {
                    // The turn demonstrably runs and cannot take input: wait
                    // for it to end (the watchdog bounds the wait).
                    true
                } else if let Some(found) = steer_mismatch_found(&msg) {
                    // Another turn replaced the one we named: steer into it.
                    self.turns.active = Some(found);
                    false
                } else {
                    // "no active turn": whatever we believed was running is
                    // not, so the message starts the next turn.
                    if self.turns.active.as_deref() == Some(expected.as_str()) {
                        self.turns.forget();
                    }
                    false
                };
                self.way.take_back(&prompt.uuid);
                self.held.push_front(Held {
                    prompt,
                    images,
                    after_turn,
                    attempts,
                    since,
                });
                Vec::new()
            }
            Inflight::Access(access) => {
                access.refused();
                tracing::warn!(session = %session_id, error = %err, "codex refused the access change; the next turn states it");
                Vec::new()
            }
            Inflight::ModelSwitch => {
                tracing::warn!(session = %session_id, error = %err, "codex thread/settings/update failed");
                vec![AgentUpdate::Error(format!(
                    "codex thread/settings/update failed: {msg}"
                ))]
            }
            Inflight::Interrupt => {
                tracing::warn!(session = %session_id, error = %err, "codex turn/interrupt refused");
                // Refused because the turn already ended is not a failure.
                if self.turns.active.is_some() {
                    vec![AgentUpdate::Error(format!(
                        "codex turn/interrupt failed: {msg}"
                    ))]
                } else {
                    Vec::new()
                }
            }
        })
    }
}

/// The turn a refused steer found running instead, from codex's
/// "expected active turn id `a` but found `b`" (`ExpectedTurnMismatch`).
pub(super) fn steer_mismatch_found(msg: &str) -> Option<String> {
    let rest = msg.split_once("but found `")?.1;
    let found = rest.split_once('`')?.0.trim();
    (!found.is_empty()).then(|| found.to_string())
}

pub(super) fn send_turn(
    out_tx: &mpsc::UnboundedSender<Value>,
    id: u64,
    thread_id: &str,
    prompt: &Prompt,
    images: &[crate::session::images::ImageInput],
    policy: &TurnPolicy,
    switch: Option<&crate::session::ModelSwitch>,
) {
    let mut request = turn_start_request_with(id, thread_id, prompt, images, policy);
    if let Some(switch) = switch {
        stamp_switch(&mut request["params"], switch);
    }
    let _ = out_tx.send(request);
}

/// `model` / `effort` as both `turn/start` and `thread/settings/update` spell
/// them. One left out is left as it is.
fn stamp_switch(params: &mut Value, switch: &crate::session::ModelSwitch) {
    if let Some(m) = &switch.model {
        params["model"] = json!(m);
    }
    if let Some(e) = &switch.effort {
        params["effort"] = json!(e);
    }
}

/// What a switch codex accepted changes on the row.
fn switched(switch: &crate::session::ModelSwitch) -> Vec<AgentUpdate> {
    let mut updates = Vec::new();
    if let Some(effort) = &switch.effort {
        updates.push(AgentUpdate::Effort(effort.clone()));
    }
    if let Some(model) = &switch.model {
        updates.push(AgentUpdate::Usage {
            model: Some(model.clone()),
            input_tokens: None,
            output_tokens: None,
            cached_input_tokens: None,
            cost_usd: None,
            context_tokens: None,
            context_window: None,
        });
    }
    updates
}

/// Apply a live model/effort switch to a joined thread: at once where codex
/// takes `thread/settings/update` from us, else with the next `turn/start`,
/// whose override holds for that turn and every one after it.
pub(super) fn switch_model(
    out_tx: &mpsc::UnboundedSender<Value>,
    req_id: &mut u64,
    thread_id: &str,
    switch: crate::session::ModelSwitch,
    input: &mut TurnInput,
) {
    if input.settings_update {
        send_model_switch(out_tx, req_id, thread_id, &switch, input);
    } else {
        merge_pending_switch(&mut input.next_switch, switch);
    }
}

/// Push a `thread/settings/update` for a live model/effort switch (experimental
/// API: codex refuses it from a client that did not opt in). Partial params
/// leave the untouched setting as is; confirmation returns via the
/// `thread/settings/updated` notification.
pub(super) fn send_model_switch(
    out_tx: &mpsc::UnboundedSender<Value>,
    req_id: &mut u64,
    thread_id: &str,
    switch: &crate::session::ModelSwitch,
    input: &mut TurnInput,
) {
    let mut params = json!({ "threadId": thread_id });
    stamp_switch(&mut params, switch);
    *req_id += 1;
    input.track(*req_id, Inflight::ModelSwitch);
    let _ = out_tx.send(json!({
        "jsonrpc": "2.0",
        "id": *req_id,
        "method": "thread/settings/update",
        "params": params,
    }));
}

/// Fold a new switch into a stashed one (or start one), so a burst of switches
/// requested before the thread joins collapses to the latest value per field
/// rather than dropping all but one.
pub(super) fn merge_pending_switch(
    pending: &mut Option<crate::session::ModelSwitch>,
    switch: crate::session::ModelSwitch,
) {
    match pending {
        Some(existing) => {
            if switch.model.is_some() {
                existing.model = switch.model;
            }
            if switch.effort.is_some() {
                existing.effort = switch.effort;
            }
        }
        None => *pending = Some(switch),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    fn sent(uuid: &str, text: &str) -> Prompt {
        Prompt {
            uuid: uuid.into(),
            text: text.into(),
        }
    }

    fn user_item(turn: &str, text: &str) -> Value {
        user_item_id(&format!("{turn}/{text}"), turn, text)
    }

    fn user_item_id(id: &str, turn: &str, text: &str) -> Value {
        json!({"threadId":"th","turnId":turn,"item":{"type":"userMessage","id":id,"content":[{"type":"text","text":text}]}})
    }

    /// Two identical sends land in their own turns: each codex item claims
    /// one send once, its completed copy claims nothing, and a completed item
    /// whose start was missed still places its send.
    #[test]
    fn identical_sends_are_placed_in_their_own_turns() {
        let mut h = HistoryControls::default();
        h.expect(sent("m1", "again"));
        h.expect(sent("m2", "again"));
        h.expect(sent("m3", "again"));
        h.observe("turn/started", &json!({"turn":{"id":"t1"}}));
        h.observe("item/started", &user_item_id("i1", "t1", "again"));
        h.observe("item/completed", &user_item_id("i1", "t1", "again"));
        h.observe("turn/started", &json!({"turn":{"id":"t2"}}));
        h.observe("item/started", &user_item_id("i2", "t2", "again"));
        h.observe("item/completed", &user_item_id("i2", "t2", "again"));
        h.observe("turn/started", &json!({"turn":{"id":"t3"}}));
        // Only the completed notification reached us for this one.
        h.observe("item/completed", &user_item_id("i3", "t3", "again"));
        assert_eq!(h.turn_of("m1"), Some("t1"));
        assert_eq!(h.turn_of("m2"), Some("t2"));
        assert_eq!(h.turn_of("m3"), Some("t3"));
        assert_eq!(
            h.fork_point("m3"),
            Ok(json!({"lastTurnId":"t2","before":"m3"}))
        );
    }

    /// Each sent message is placed in the turn codex put it in; the fork
    /// point before a message is the turn before its turn.
    #[test]
    fn history_controls_place_messages_in_turns() {
        let mut h = HistoryControls::default();
        h.expect(sent("m1", "first"));
        h.expect(sent("m2", "second"));
        h.expect(sent("m3", "steered"));
        h.observe("turn/started", &json!({"turn":{"id":"t1"}}));
        h.observe("item/started", &user_item("t1", "first"));
        h.observe("turn/started", &json!({"turn":{"id":"t2"}}));
        h.observe("item/started", &user_item("t2", "second"));
        h.observe("item/started", &user_item("t2", "steered"));
        // The completed copy of the same item claims nothing new.
        h.observe("item/completed", &user_item("t2", "second"));
        assert_eq!(h.turn_of("m1"), Some("t1"));
        assert_eq!(h.turn_of("m2"), Some("t2"));
        assert_eq!(h.turn_of("m3"), Some("t2"));
        assert_eq!(h.first_user_in("t2"), Some("m2"));
        assert_eq!(
            h.fork_point("m2"),
            Ok(json!({"lastTurnId":"t1","before":"m2"}))
        );
        assert!(h
            .fork_point("m1")
            .unwrap_err()
            .contains("nothing comes before"));
        assert!(h.fork_point("zz").unwrap_err().contains("unknown"));
    }

    /// After a resume the first turn heard of is not the thread's first.
    #[test]
    fn a_fork_at_the_first_message_heard_of_has_what_the_rollout_says_came_before() {
        let fork_at = |id: &str| SessionControlAction::ForkPoint {
            user_message_id: id.into(),
        };
        let mut h = HistoryControls::default();
        for (turn, id) in [("t2", "m2"), ("t3", "m3")] {
            h.expect(sent(id, id));
            h.observe("turn/started", &json!({"turn":{"id":turn}}));
            h.observe("item/started", &user_item(turn, id));
        }
        assert!(h.is_new(&fork_at("m2")) && !h.is_new(&fork_at("m3")));
        h.learn(CodexTurns {
            turns: ["t1", "t2", "t3"].map(String::from).into(),
            sent: [("m1", "t1"), ("m2", "t2")]
                .map(|(id, turn)| (id.into(), turn.into()))
                .into(),
        });
        assert!(!h.is_new(&fork_at("m2")));
        let point = json!({"lastTurnId":"t1","before":"m2"});
        assert_eq!(h.fork_point("m2"), Ok(point));
    }

    /// `thread/compact/start` and `thread/revert` go out with fresh ids and
    /// resolve on their responses; a confirmed revert forgets the dropped
    /// turns and names the user message to cut the conversation at.
    #[test]
    fn history_controls_compact_and_revert_round_trip() {
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
        let mut req_id = 10;
        let mut h = HistoryControls::default();
        h.expect(sent("m1", "first"));
        h.expect(sent("m2", "second"));
        h.observe("turn/started", &json!({"turn":{"id":"t1"}}));
        h.observe("item/started", &user_item("t1", "first"));
        h.observe("turn/started", &json!({"turn":{"id":"t2"}}));
        h.observe("item/started", &user_item("t2", "second"));
        let control = |action| {
            let (reply, verdict) = tokio::sync::oneshot::channel();
            (ManagedSessionControl { action, reply }, verdict)
        };

        let (c, mut verdict) = control(SessionControlAction::Compact { instructions: None });
        h.act(c, Some("th"), &out_tx, &mut req_id);
        let sent = out_rx.try_recv().unwrap();
        assert_eq!(sent["method"], "thread/compact/start");
        assert_eq!(sent["params"], json!({"threadId":"th"}));
        assert_eq!(sent["id"], 11);
        assert!(
            h.settle(&json!({"method":"turn/started","id":11}))
                .is_none(),
            "notifications are not answers"
        );
        assert_eq!(
            h.settle(&json!({"jsonrpc":"2.0","id":11,"result":{}})),
            Some(None)
        );
        assert_eq!(verdict.try_recv().unwrap(), Ok(json!({})));

        let (c, mut verdict) = control(SessionControlAction::Revert {
            user_message_id: Some("m2".into()),
            before_turn_id: None,
        });
        h.act(c, Some("th"), &out_tx, &mut req_id);
        let sent = out_rx.try_recv().unwrap();
        assert_eq!(sent["method"], "thread/revert");
        assert_eq!(sent["params"], json!({"threadId":"th","beforeTurnId":"t2"}));
        assert_eq!(
            h.settle(&json!({"id":12,"result":{"thread":{"id":"th"},"turnsBackwardsCursor":null}})),
            Some(Some("m2".into()))
        );
        assert!(verdict.try_recv().unwrap().is_ok());
        assert_eq!(h.turn_of("m2"), None, "the dropped turn is forgotten");
        assert_eq!(h.turn_of("m1"), Some("t1"));

        // A refused revert is reported and cuts nothing.
        let (c, mut verdict) = control(SessionControlAction::Revert {
            user_message_id: None,
            before_turn_id: Some("t1".into()),
        });
        h.act(c, Some("th"), &out_tx, &mut req_id);
        let _ = out_rx.try_recv().unwrap();
        assert_eq!(
            h.settle(&json!({"id":13,"error":{"code":-32600,"message":"thread is not paginated"}})),
            Some(None)
        );
        assert_eq!(
            verdict.try_recv().unwrap(),
            Err("thread is not paginated".into())
        );

        // Unknown messages, no thread yet, and file rewinds are refused
        // without asking codex.
        let (c, mut verdict) = control(SessionControlAction::Revert {
            user_message_id: Some("zz".into()),
            before_turn_id: None,
        });
        h.act(c, Some("th"), &out_tx, &mut req_id);
        assert!(verdict.try_recv().unwrap().is_err());
        let (c, mut verdict) = control(SessionControlAction::Compact { instructions: None });
        h.act(c, None, &out_tx, &mut req_id);
        assert!(verdict.try_recv().unwrap().is_err());
        let (c, mut verdict) = control(SessionControlAction::RewindFiles {
            user_message_id: "m1".into(),
            dry_run: false,
        });
        h.act(c, Some("th"), &out_tx, &mut req_id);
        assert!(verdict
            .try_recv()
            .unwrap()
            .unwrap_err()
            .contains("does not checkpoint files"));
        assert!(out_rx.try_recv().is_err());
    }

    #[test]
    fn turn_tracker_names_the_running_turn_and_holds_an_early_interrupt() {
        let started = json!({"method":"turn/started","params":{"threadId":"t","turn":{"id":"u1"}}});
        let completed = json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"u1","status":"completed"}}});
        let mut turns = TurnTracker::default();
        // Idle: nothing to interrupt, and nothing is aimed at a later turn.
        assert_eq!(turns.request_interrupt(), None);
        assert_eq!(
            turns.observe(&started, Some("t")),
            None,
            "idle interrupt was dropped"
        );
        assert_eq!(turns.request_interrupt().as_deref(), Some("u1"));
        assert_eq!(turns.observe(&completed, Some("t")), None);
        assert_eq!(turns.request_interrupt(), None);
        // A late turn/start response cannot revive the finished turn.
        assert_eq!(
            turns.observe(&json!({"id":5,"result":{"turn":{"id":"u1"}}}), Some("t")),
            None
        );
        assert_eq!(turns.request_interrupt(), None);

        // Interrupt between our turn/start and the turn's id: held, then sent.
        turns.sent_turn();
        assert_eq!(turns.request_interrupt(), None);
        assert_eq!(
            turns
                .observe(
                    &json!({"method":"turn/started","params":{"turn":{"id":"u2"}}}),
                    Some("t")
                )
                .as_deref(),
            Some("u2")
        );
        // The response may also carry the id first.
        let mut turns = TurnTracker::default();
        turns.sent_turn();
        assert_eq!(turns.request_interrupt(), None);
        assert_eq!(
            turns
                .observe(
                    &json!({"id":9,"result":{"turn":{"id":"u3","status":"inProgress"}}}),
                    Some("t")
                )
                .as_deref(),
            Some("u3")
        );
        assert_eq!(
            turn_interrupt_request(4, "t", "u3")["params"],
            json!({"threadId":"t","turnId":"u3"})
        );
    }

    #[test]
    fn merge_pending_switch_starts_and_overrides_per_field() {
        use crate::session::ModelSwitch;
        let mut pending: Option<ModelSwitch> = None;
        // First switch seeds the slot.
        merge_pending_switch(
            &mut pending,
            ModelSwitch {
                model: Some("gpt-5.5-codex".into()),
                effort: None,
            },
        );
        let p = pending.clone().unwrap();
        assert_eq!(p.model.as_deref(), Some("gpt-5.5-codex"));
        assert_eq!(p.effort, None);
        // A later switch that only sets effort keeps the earlier model.
        merge_pending_switch(
            &mut pending,
            ModelSwitch {
                model: None,
                effort: Some("high".into()),
            },
        );
        let p = pending.clone().unwrap();
        assert_eq!(p.model.as_deref(), Some("gpt-5.5-codex"));
        assert_eq!(p.effort.as_deref(), Some("high"));
        // A later switch that sets model overrides only the model.
        merge_pending_switch(
            &mut pending,
            ModelSwitch {
                model: Some("gpt-5.5".into()),
                effort: None,
            },
        );
        let p = pending.unwrap();
        assert_eq!(p.model.as_deref(), Some("gpt-5.5"));
        assert_eq!(p.effort.as_deref(), Some("high"));
    }
}
