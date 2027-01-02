//! The session store: the daemon's in-memory owner of every session row and
//! the live plumbing around it. [`SessionStore`] is a facade; its parts live
//! in the submodules below, each an `impl SessionStore` block (plus the
//! sub-structs it owns) for one area:
//!
//! - [`registry`]: rows, generations, hydrate, aliasing, teardown, ghost sweep
//! - [`hooks`]: the hook gate and decisions, hook ingest, status line
//! - [`pty`]: [`PtyHub`] — wrappers, PTY children, output, paste, PTY mode switch
//! - [`messages`]: chat submission, the deferred queue and the verify ladder
//! - [`pending`]: the pending funnel and model-selection epochs
//! - [`channels`]: [`ManagedChannels`] — managed drivers' capability channels
//! - [`account_usage`]: [`AccountUsageCache`] — the Claude account-usage cache
//! - [`lifecycle`]: managed lifecycle, driver row writes, subagents,
//!   background tasks, artifact enrichment, idle shutdown

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use dashmap::{DashMap, DashSet};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{broadcast, mpsc, oneshot, Mutex};

use time::OffsetDateTime;

use super::account_usage::{AccountUsage, UsageError, UsageFailure};
use super::conversation::{ConversationItem, ConversationStore};
use super::permission_mode::{classify_screen, PermissionMode, PermissionSwitchError};
use super::state::{
    ContextUsageState, HookEvent, Pending, PendingOwner, PendingWrite, Plan, Provider, SessionMode,
    SessionState, StatusLine, SubagentInfo, SubagentStatus, SubagentUpdate, Transport,
    CLAUDE_FIVE_HOUR_WINDOW_MINUTES, CLAUDE_SEVEN_DAY_WINDOW_MINUTES,
};
use crate::protocol::WrapperMessage;

mod account_usage;
mod channels;
mod composer;
mod hooks;
mod lifecycle;
mod messages;
mod pending;
mod pty;
mod registry;
mod silence;
#[cfg(test)]
mod tests;

use account_usage::AccountUsageCache;
pub use account_usage::AccountUsageFailure;
pub use channels::{
    ConfirmedModelSwitch, ManagedAnswer, ManagedDecision, ManagedPermissionSwitch, ManagedPrompt,
    ManagedSessionControl, ManagedTaskControl, ManagedTaskStop, ManagedYoloHandle, ModelSwitch,
    SessionControlAction, MODEL_SWITCH_CONFIRM_TIMEOUT,
};
use channels::{ManagedChannels, ManagedInput};
use lifecycle::ScheduledWakes;
pub use lifecycle::{IdleShutdownSource, ScheduledWake, STATUS_PUBLISH_DEBOUNCE};
use messages::PendingMessage;
pub use messages::{Delivery, MessageOutcome, MessageSender};
pub use pending::PostSwitchContextConfirmation;
use pending::{
    reconcile_context_health, reconcile_model_telemetry, MODEL_CONFIRMATION_MAX_SUPPRESSIONS,
};
use pty::PtyHub;
pub use pty::{OutputBuffer, WrapperHandle};
pub(crate) use registry::ReadBack;

const BROADCAST_CAPACITY: usize = 256;
const HOOK_BROADCAST_CAPACITY: usize = 256;
const STATUS_BROADCAST_CAPACITY: usize = 256;

fn now_millis() -> i64 {
    let now = OffsetDateTime::now_utc();
    now.unix_timestamp() * 1000 + i64::from(now.millisecond())
}

/// Seed process-local context epochs from wall-clock nanoseconds so a daemon
/// restart cannot recycle the small counters a still-visible old snapshot used.
/// The in-process atomic then makes every ownership boundary unique even when
/// several sessions are registered in the same clock tick.
fn context_epoch_seed() -> u64 {
    OffsetDateTime::now_utc()
        .unix_timestamp_nanos()
        .try_into()
        .unwrap_or(1)
        .max(1)
}

#[derive(Clone, Debug)]
pub struct SessionUpdate {
    pub session_id: String,
    pub event: String,
    pub state: SessionState,
}

/// A statusLine tick for one session. Broadcast on its own channel (not the
/// hook fanout) because the statusLine command fires very frequently — routing
/// it through `hook_tx` would flood the SQLite persistence task.
#[derive(Clone, Debug, serde::Serialize)]
pub struct StatusLineUpdate {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub status_line: StatusLine,
}

/// What [`SessionStore::forget_stopped`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Forget {
    /// The stopped row was resident and is gone.
    Removed,
    /// Nothing was resident under that id.
    NotResident,
    /// The session is live; nothing was removed.
    Live,
}

#[derive(Clone)]
pub struct SessionStore {
    pub(crate) execution_scope: Option<crate::execution::ExecutionScope>,
    pub(crate) engines: crate::execution::EngineRegistry,
    /// Wrapper/PTY handles, the output ring and paste/geometry tracking.
    pty: PtyHub,
    /// The per-capability channels managed drivers register.
    channels: ManagedChannels,
    /// The Claude account-usage readings and poll failures per config root.
    account_usage: AccountUsageCache,
    states: Arc<DashMap<String, SessionState>>,
    update_tx: broadcast::Sender<SessionUpdate>,
    /// Raw hook events fanout — every inbound HookEvent is broadcast here
    /// before state-machine processing, so clients that want the unaggregated
    /// stream (e.g. a richer external session store) can subscribe.
    hook_tx: broadcast::Sender<HookEvent>,
    /// StatusLine fanout — kept separate from `hook_tx` so the high-frequency
    /// statusLine ticks never reach the SQLite persistence task.
    status_tx: broadcast::Sender<StatusLineUpdate>,
    /// Per-session opt-in for the deferred-hook gateway. When `true`,
    /// PreToolUse hook responses are parked until a client decides
    /// (or until the daemon's timeout fires).
    gates: Arc<DashMap<String, bool>>,
    /// Currently-parked decision for a session, keyed by session_id.
    /// At most one is outstanding because Claude Code is blocked on it.
    decisions: Arc<DashMap<String, oneshot::Sender<Value>>>,
    /// Alias map: claude's hook session_id → our canonical (spawn) session_id,
    /// for hooks that do not say their terminal (see `left_for`).
    aliases: Arc<DashMap<String, String>>,
    /// Chat messages received via `/message` while the session wasn't yet in
    /// `Input` mode — cold-start `Unknown`, or mid-turn `Responding`. Flushed
    /// in order the instant the session transitions to `Input`, then sent as a
    /// single atomic `line + \r` frame. This is what makes the first message
    /// after spawn reliable instead of racing a raw PTY write against the TUI's
    /// cold-start render (the "typed but not sent" bug).
    pending_messages: Arc<DashMap<String, Vec<PendingMessage>>>,
    /// Claude's and Codex's messages on their way to the agent.
    unsent: super::unsent::Unsent,
    /// The message each session was spawned with, for as long as the session
    /// lives. Its driver records it in the conversation only once it has
    /// started, so until then this is all there is of the conversation (see
    /// `first_message`).
    first_messages: Arc<DashMap<String, String>>,
    /// When each session last transitioned into `Input`. The scheduled flush
    /// settles [`FLUSH_DELAY_MS`] past this instant, so a send into a prompt
    /// that has been idle for a while injects immediately while a send racing
    /// a just-closed turn waits out the TUI's composer redraw.
    input_since: Arc<DashMap<String, tokio::time::Instant>>,
    /// Monotonic per-session flush generation. Every (re)schedule and every
    /// queue clear bumps it; an in-flight flush/verify task re-checks its
    /// captured epoch at each step and aborts when superseded, so corrective
    /// CRs can never stack up from overlapping tasks.
    flush_epochs: Arc<DashMap<String, u64>>,
    /// When a client last wrote *raw* bytes to the session (terminal
    /// keystrokes via `/input`, picker answers via `/answer`). The verify
    /// ladder aborts if this postdates its flush: the composer content is no
    /// longer known-ours, and a corrective CR could submit a user's draft.
    client_input_at: Arc<DashMap<String, tokio::time::Instant>>,
    /// Monotonic spawn generation per session id.
    ///
    /// A restart reuses the id on purpose — the desktop, the TUI and the brain
    /// all close a session and immediately respawn with `resume` pinned to the
    /// same id — and every close path is fire-and-forget: `terminate_managed`
    /// only drops the input sender, `POST /signal` only sends SIGTERM. Neither
    /// waits for the child to die, so the *old* life's teardown routinely runs
    /// after its successor has already registered under that id. Teardown is
    /// therefore gated on still owning the generation it was born with; a stale
    /// caller reaps only its own child and leaves the store alone.
    generations: Arc<DashMap<String, u64>>,
    /// The generation of each session whose driver has put its last word into
    /// the chat, see [`SessionStore::said_last_words`].
    last_words: Arc<DashMap<String, u64>>,
    /// Who was put in a conversation that may be another's, and its
    /// transcript: see [`SessionStore::was_put_in`].
    put_in: Arc<DashMap<String, (String, String)>>,
    /// The generation of each session whose driver winds down and may still
    /// add to the chat, see [`SessionStore::is_ending`].
    ending: Arc<DashMap<String, u64>>,
    /// Process-local, restart-distinct source for context telemetry ownership.
    context_telemetry_epochs: Arc<AtomicU64>,
    /// Sessions with a provider-status publish scheduled (see
    /// [`Self::update_provider_status`]).
    status_publishes: Arc<DashSet<String>>,
    /// Session ids for daemon-owned keep-warm pings (see `daemon::heartbeat`).
    /// A warm ping runs a real headless `claude`, whose Claude Code hooks would
    /// otherwise register a stray session and surface it in the sidebar / recent
    /// / fleet. The ping is pinned to `claude --session-id <uuid>` and that uuid
    /// is marked here, so `ingest` drops its hooks entirely: a warm is recorded
    /// in the `heartbeats` table, never as a session.
    heartbeat_ids: Arc<DashSet<String>>,
    /// Native managed sessions' last idle-relevant activity: when it
    /// happened, and a sequence number the idle fence compares exactly (two
    /// `Instant`s can tie on a coarse clock). Present exactly while a
    /// managed driver is registered; see [`SessionStore::stop_idle_sessions`].
    managed_activity: Arc<DashMap<String, (tokio::time::Instant, u64)>>,
    /// When each session last showed a sign of life (epoch ms); see
    /// [`Self::note_sign`].
    signs: Arc<DashMap<String, i64>>,
    activity_seq: Arc<AtomicU64>,
    /// Wakes an agent arranged for itself, per session (see [`ScheduledWake`]).
    scheduled_wakes: Arc<DashMap<String, ScheduledWakes>>,
    /// Idle shutdown threshold in seconds; 0 = off. Host-set at runtime.
    idle_shutdown_secs: Arc<AtomicU64>,
    /// When set, the host's live source for that threshold, read on every
    /// idle sweep (so a config edit by any writer applies within a minute).
    idle_shutdown_source: Arc<std::sync::RwLock<Option<IdleShutdownSource>>>,
    /// The Claude stream driver's pid-proof retries, per session.
    proof_retries: Arc<super::background_tasks::ProofRetries>,
    /// Turn checkpoints: per-session workers and their settings source.
    checkpoints: super::checkpoints::Checkpoints,
    /// The engine's pre-warmed Claude stream CLIs (see
    /// [`crate::providers::claude_stream::warm`]).
    pub(crate) warm: crate::providers::claude_stream::warm::WarmSlot,
}

impl SessionStore {
    /// The engine's pre-warmed Claude stream CLIs, for integration tests.
    #[doc(hidden)]
    pub fn prewarms(&self) -> &crate::providers::claude_stream::warm::WarmSlot {
        &self.warm
    }

    pub fn new() -> Self {
        let (update_tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        let (hook_tx, _) = broadcast::channel(HOOK_BROADCAST_CAPACITY);
        let (status_tx, _) = broadcast::channel(STATUS_BROADCAST_CAPACITY);
        Self {
            execution_scope: None,
            engines: crate::execution::EngineRegistry::default(),
            pty: PtyHub::default(),
            channels: ManagedChannels::default(),
            account_usage: AccountUsageCache::default(),
            states: Arc::new(DashMap::new()),
            update_tx,
            hook_tx,
            status_tx,
            gates: Arc::new(DashMap::new()),
            decisions: Arc::new(DashMap::new()),
            aliases: Arc::new(DashMap::new()),
            pending_messages: Arc::new(DashMap::new()),
            unsent: Default::default(),
            first_messages: Arc::new(DashMap::new()),
            input_since: Arc::new(DashMap::new()),
            flush_epochs: Arc::new(DashMap::new()),
            client_input_at: Arc::new(DashMap::new()),
            generations: Arc::new(DashMap::new()),
            last_words: Arc::new(DashMap::new()),
            put_in: Arc::new(DashMap::new()),
            ending: Arc::new(DashMap::new()),
            context_telemetry_epochs: Arc::new(AtomicU64::new(context_epoch_seed())),
            status_publishes: Arc::new(DashSet::new()),
            heartbeat_ids: Arc::new(DashSet::new()),
            managed_activity: Arc::new(DashMap::new()),
            signs: Arc::new(DashMap::new()),
            activity_seq: Arc::new(AtomicU64::new(0)),
            scheduled_wakes: Arc::default(),
            idle_shutdown_secs: Arc::new(AtomicU64::new(0)),
            idle_shutdown_source: Arc::new(std::sync::RwLock::new(None)),
            proof_retries: Arc::default(),
            checkpoints: super::checkpoints::Checkpoints::default(),
            warm: Default::default(),
        }
    }
    /// The turn checkpoint service (see [`super::checkpoints`]).
    pub fn checkpoints(&self) -> &super::checkpoints::Checkpoints {
        &self.checkpoints
    }
    pub(crate) fn unsent(&self) -> &super::unsent::Unsent {
        &self.unsent
    }
    /// The pid-proof retries in flight for this store's sessions.
    pub(crate) fn proof_retries(&self) -> &super::background_tasks::ProofRetries {
        &self.proof_retries
    }
}

impl Default for SessionStore {
    fn default() -> Self {
        Self::new()
    }
}
