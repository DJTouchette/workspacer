//! A session's state machine ([`SessionState`]) and the types it is made of.

mod capabilities;
mod hooks;
mod pending;
mod plan;
mod status_line;
mod subagents;
#[cfg(test)]
mod tests;
mod turn;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;

pub use capabilities::{Capabilities, ContextInventory, ContextItem};
pub use hooks::{HookEvent, HookEventKind};
pub use pending::{Pending, PendingOption, PendingOwner, PendingQuestion, PendingWrite};
pub use plan::{Plan, PlanStatus, PlanStep};
pub use status_line::{
    ContextHealth, ContextUsageState, StatusLine, Used, CLAUDE_FIVE_HOUR_WINDOW_MINUTES,
    CLAUDE_SEVEN_DAY_WINDOW_MINUTES,
};
pub use subagents::{SubagentInfo, SubagentStatus, SubagentUpdate};

/// What Claude Code is doing right now, as far as the daemon can tell.
///
/// Driven by hook events. `Approval` and `Question` are both paused states;
/// they override `Responding` because while a picker is up, Claude is waiting
/// on the user — it is not actively working.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum SessionMode {
    /// No hook has fired yet. We're in TUI startup, OAuth, or first-run
    /// setup. The wrapper can still read/write bytes, but mode-specific
    /// endpoints don't know what to do.
    #[default]
    Unknown,
    /// Chat prompt is up. Ready to receive a user message.
    Input,
    /// Claude is producing a turn — streaming, thinking, or running a
    /// tool that didn't need approval.
    Responding,
    /// `PermissionRequest`-style pause. Claude is waiting on a yes/no
    /// (or yes/no/always) decision before running a tool.
    Approval,
    /// `AskUserQuestion` tool call is open. Claude is asking the user a
    /// free-form question with one or more multiple-choice options.
    Question,
    /// Session has ended.
    Stopped,
}

/// The engine's mode at the boundary: the kernel's
/// [`workspacer_kernel::SessionMode`] carries the same six wire strings plus an
/// `Other` fallback for clients. Claudemon keeps its own closed, `Copy` enum
/// internally (it is the only producer, so it never needs the fallback).
impl From<SessionMode> for workspacer_kernel::SessionMode {
    fn from(mode: SessionMode) -> Self {
        match mode {
            SessionMode::Unknown => Self::Unknown,
            SessionMode::Input => Self::Input,
            SessionMode::Responding => Self::Responding,
            SessionMode::Approval => Self::Approval,
            SessionMode::Question => Self::Question,
            SessionMode::Stopped => Self::Stopped,
        }
    }
}

/// The inverse of the `From` above; a kernel `Other(_)` mode (a newer peer's)
/// has no engine equivalent and comes back as the error.
impl TryFrom<workspacer_kernel::SessionMode> for SessionMode {
    type Error = workspacer_kernel::SessionMode;

    fn try_from(mode: workspacer_kernel::SessionMode) -> Result<Self, Self::Error> {
        use workspacer_kernel::SessionMode as Kernel;
        Ok(match mode {
            Kernel::Unknown => Self::Unknown,
            Kernel::Input => Self::Input,
            Kernel::Responding => Self::Responding,
            Kernel::Approval => Self::Approval,
            Kernel::Question => Self::Question,
            Kernel::Stopped => Self::Stopped,
            other @ Kernel::Other(_) => return Err(other),
        })
    }
}

/// How the daemon talks to a session's agent process: the shared kernel's
/// [`workspacer_kernel::Transport`], wire-identical to the enum that lived
/// here (`"pty"` / `"stream"`, default `Pty`).
///
/// `Pty` is the classic path: the agent's own TUI in a pseudo-terminal, state
/// reconstructed from hooks + screen scraping. `Stream` is the headless
/// stream-json path (`claude --print --input-format stream-json …`), where the
/// managed driver in `providers::claude_stream` owns the state machine via the
/// CLI's control protocol and hooks are enrichment-only (see
/// `SessionStore::ingest`). The engine never produces the kernel's `Unknown`
/// fallback; it only exists so a row from a newer peer still parses.
pub use turn::{TurnEnd, TurnFacts, TurnOutcome};
pub use workspacer_kernel::Transport;

/// Which agent backend drives a session: the shared kernel's
/// [`workspacer_kernel::Provider`] (`"claude"`, `"codex"`, …, default
/// Claude). Re-exported so engine code names one type.
pub use workspacer_kernel::Provider;

/// How long a stopped session may sit idle before it's archived (hidden from
/// the default list but kept on disk and resumable). Seven days covers any
/// agent you'd realistically come back to.
pub const ARCHIVE_AFTER_SECONDS: i64 = 7 * 24 * 60 * 60;

/// One session's state machine: the engine's internal model.
///
/// Not a wire type. What clients see is [`super::snapshot::SessionSnapshot`],
/// built from this by `SessionSnapshot::from_state`; that DTO owns every
/// publication rule (names, `null` vs omitted, flattening), and the field
/// comments below that say "on the wire" or "omitted when empty" describe it.
/// There is deliberately no `Serialize` here, so the state machine cannot be
/// published by accident.
///
/// Nothing persists this through serde either: the SQLite store records
/// column facts (`store::history::HistoryFacts`) and `hydrate` rebuilds rows
/// from them. The `Deserialize` impl, and with it every `#[serde(...)]`
/// attribute below, exists for one reader only: decoding a published
/// snapshot back into a state (the watch TUI, `tui::app`, and the old-row
/// compatibility tests). `default` lets a row from an older daemon omit a
/// field; `skip` marks bookkeeping the snapshot never carries, which
/// therefore always decodes to its default.
#[derive(Debug, Clone, Deserialize)]
pub struct SessionState {
    /// Host-owned, read-only execution identity; absent on old peers.
    #[serde(default)]
    pub execution_engine: Option<crate::execution::EngineLease>,
    pub session_id: String,
    pub cwd: Option<String>,
    pub mode: SessionMode,
    /// What the user is being asked for right now — the single displayed card.
    ///
    /// Private on purpose: this is the field whose unattributed writes wedged
    /// real sessions. Read it with [`SessionState::pending`]; write it only
    /// through [`SessionState::write_pending`] / [`SessionState::clear_pending`],
    /// which keep [`Self::pending_owner`] and [`Self::displaced_pending`] in
    /// step. A feed that cannot name itself cannot touch it.
    #[serde(skip)]
    pending_card: Option<Pending>,
    /// Which feed raised [`Self::pending_card`]; `None` when the slot is empty.
    /// Bookkeeping for the write funnel, never sent to clients.
    #[serde(skip)]
    pending_owner: Option<PendingOwner>,
    /// The other feed's request, displaced by the one currently on the card,
    /// with the mode it was parked under. Restored when the card is released.
    /// At most one, because each feed has at most one request outstanding.
    #[serde(skip)]
    displaced_pending: Option<(PendingOwner, Pending, SessionMode)>,
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    /// Main-thread tool calls: `PreToolUse` hooks for a terminal agent, the
    /// stream driver's own count for a stream session.
    pub tool_calls: u64,
    /// How many messages this session was sent: `UserPromptSubmit` hooks for
    /// a terminal agent, the stream driver's own count for a stream session
    /// (`SessionStore::raise_use`). Restored on boot (`SessionStore::hydrate`).
    /// Zero is not proof of disuse: stream sessions were not counted before,
    /// and their old rows say 0 (see [`super::evidence`]).
    #[serde(default)]
    pub user_prompts: u64,
    /// The first message, once this engine has seen it, for its history row.
    #[serde(skip)]
    pub first_prompt: Option<String>,
    /// History holds a first prompt or a transcript copy for this session, or
    /// its transcript was seen on disk.
    #[serde(skip)]
    pub conversation_on_record: bool,
    /// When the disk was last looked at for this row (see [`super::evidence`]).
    #[serde(skip)]
    pub looked_at: Option<std::time::Instant>,
    /// Whether anything recorded [`Self::transport`]: false on a row restored
    /// from before it was kept, which reads as the terminal default. The
    /// guess is never written back, and a resume does not rely on it.
    #[serde(default)]
    pub transport_assumed: bool,
    /// Proven, when it last stopped or was restored, that its CLI wrote no
    /// transcript (see [`super::evidence`]). Cleared by a new life or any use.
    #[serde(default)]
    pub never_written: bool,
    pub last_event: Option<String>,
    /// Absolute path to Claude's transcript JSONL, captured from the hook
    /// payload. Lets `/transcript` read the exact file even when the session id
    /// we expose (a spawn UUID) differs from Claude's own id that names the file.
    #[serde(default)]
    pub transcript_path: Option<String>,
    /// The session's other transcripts, each once, in the order Claude left
    /// them: after a `/clear` it goes on in another.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier_transcripts: Vec<String>,
    /// An engine that kept no such list left the session in the transcript
    /// `transcript_path`, which may be another's.
    #[serde(skip)]
    pub may_be_anothers: bool,
    /// That one, if something says that it is another session's: what the chat
    /// has of it goes once the session is known to be in one of its own.
    #[serde(skip)]
    pub anothers_transcript: Option<String>,
    /// The Claude config root this session was SPAWNED with — the value of
    /// `CLAUDE_CONFIG_DIR` in its spawn env, or the daemon's own default when
    /// the spawn set none. Absolute and un-normalized; `None` means the daemon
    /// did not spawn this session and genuinely does not know.
    ///
    /// This is the ATTRIBUTION KEY, and it exists because deriving it from the
    /// transcript path is a correctness hazard rather than a shortcut.
    /// `~/.claude/accounts/<name>/projects` is a SYMLINK to the shared
    /// `~/.claude/projects` (workspacer's "share memories, separate login"
    /// profile design), so both accounts write into ONE physical directory and
    /// the only thing that tells them apart is the *un-resolved* path string
    /// the CLI happened to use. One `realpath`/`canonicalize` anywhere upstream
    /// — ours or someone else's — collapses both logins onto the default
    /// account, silently and with no error, and the two accounts' usage merges.
    /// Recording the root at the source makes attribution independent of that.
    #[serde(default)]
    pub config_root: Option<String>,
    /// Latest statusLine telemetry, fed by the `/statusline` forwarder.
    #[serde(default)]
    pub status_line: Option<StatusLine>,
    /// Which agent backend drives this session: `"claude"` for the default
    /// hook + PTY sessions, or a managed adapter's name (`"codex"`, `"opencode"`,
    /// `"pi"`). Clients read this instead of guessing from spawn provenance.
    #[serde(default)]
    pub provider: Provider,
    /// Which transport drives this session: `"pty"` (default — every
    /// pre-existing row and the classic wrapper path) or `"stream"` (the
    /// headless stream-json driver). Additive and back-compatible like
    /// `provider`; serialized on every snapshot so clients can gate
    /// transport-specific affordances (e.g. no Term view for `stream`).
    #[serde(default)]
    pub transport: Transport,
    /// The permission mode the provider itself last reported (Claude stream:
    /// `system/init` and `system/status` `permissionMode`, and a confirmed
    /// `set_permission_mode`) — so a mode the CLI changed on its own (an
    /// "Allow all edits this session" grant) is visible. Omitted until known.
    #[serde(default)]
    pub permission_mode: Option<String>,
    /// Why this life ended, when it ended for a reason clients must not read
    /// as "the user or the agent finished it". Only `"idle"` today: the
    /// daemon's idle shutdown stopped a quiet session to free its process,
    /// and the session is meant to read Paused and resume on its next
    /// message. Cleared when the id starts a new life. Omitted otherwise.
    #[serde(default)]
    pub stop_reason: Option<String>,
    /// The agent's current plan / checklist, last-write-wins. Additive and
    /// back-compatible like `provider` — absent until the agent writes a plan,
    /// and omitted from the wire when empty. Fed by `SessionStore::set_plan`.
    #[serde(default)]
    pub plan: Option<Plan>,
    /// Managed-provider subagent rows. Claude PTY/stream sessions still build
    /// their detailed rows in the desktop from hook/transcript artifacts; this
    /// list is for providers whose native machine interface reports subagent
    /// identities directly (Codex app-server).
    #[serde(default)]
    pub subagents: Vec<SubagentInfo>,
    /// Context compaction, driven by the `PreCompact`/`PostCompact` hooks.
    /// `compacting` is true between the two; `last_compact_at` (unix seconds) and
    /// `compaction_count` let clients badge a recently-compacted session and
    /// surface churn. Additive/back-compatible like the fields above.
    #[serde(default)]
    pub compacting: bool,
    #[serde(default)]
    pub last_compact_at: Option<i64>,
    #[serde(default)]
    pub compaction_count: u64,
    /// Unix ms the agent is resting until: set while a managed turn sits in a
    /// timed wait (Codex Persistent mode's `sleep` tool, "Resting" in the
    /// desktop app), cleared when it wakes or the turn ends. The session is
    /// still mid-turn and spends no tokens meanwhile.
    #[serde(default)]
    pub resting_until: Option<i64>,
    /// Unix ms the previous turn ended, once a message sent from the prompt
    /// begins the next one. A queued message follows within milliseconds, so
    /// a client may never see the session at rest in between: a change of
    /// this value while it works says one turn ended and another began. A
    /// message that steers a running turn never changes it.
    #[serde(default)]
    pub previous_turn_ended_at: Option<i64>,
    /// When the session last came to rest (unix ms); taken by the message
    /// that begins the next turn.
    #[serde(skip)]
    pub rested_at: Option<i64>,
    /// How the last turn ended ([`TurnEnd`]): finished, failed, on a usage
    /// limit, stopped by somebody, or cut off as the engine went down. Absent
    /// while a turn runs and before the first one. It outlives the process:
    /// a session cut off mid-turn still says so after a restart and a resume,
    /// until its next turn begins.
    #[serde(default)]
    pub last_turn: Option<TurnEnd>,
    /// When something last happened here that somebody follows (epoch ms): a
    /// message reached the agent, a turn began or ended, or it asked for an
    /// approval or an answer. Its output in between never moves this, so a
    /// list ordered by it holds still while agents work. Absent before the
    /// first of them.
    #[serde(default)]
    pub surfaced_at: Option<i64>,
    /// Its past is being replayed (`SessionStore::replaying`): nothing in it
    /// happens now, so it moves [`Self::surfaced_at`] nowhere.
    #[serde(skip)]
    pub(crate) replaying: bool,
    /// When the entry being read back from the session's own file was written
    /// (epoch ms; 0 when it does not say). Set only while a tailer reads what
    /// the file held before it came (`SessionStore::reading_back`).
    #[serde(skip)]
    pub(crate) reading_back: Option<i64>,
    /// The compaction under way was asked for (`/compact`), so the prompt
    /// comes back after it. An automatic one goes on with its turn.
    #[serde(skip)]
    pub(super) compact_asked: bool,
    /// The turn seen to begin next has been running all along: the engine
    /// restarted beneath it.
    #[serde(skip)]
    pub(crate) turn_continues: bool,
    /// The card just parked is not the one that was up.
    #[serde(skip)]
    card_opened: bool,
    /// Since when the running turn has shown no sign of life (epoch ms): no
    /// output, and no command of its own running. `None` until that has
    /// lasted a few minutes; see `SessionStore::mark_quiet`.
    #[serde(default)]
    pub quiet_since: Option<i64>,
    /// When the interrupt was sent that the running turn has not answered
    /// (epoch ms); see `SessionStore::watch_interrupt`.
    #[serde(default)]
    pub interrupt_unanswered: Option<i64>,
    /// What is known so far of how the running turn will end.
    #[serde(skip)]
    pub turn: TurnFacts,
    /// The workflow runs' agents that were at work when the engine before this
    /// one went, and when this one began (Unix ms). They still are if the
    /// session's process is there, or if they write again.
    #[serde(skip)]
    pub cut_off_agents: (Vec<String>, i64),
    /// Live background tasks visible on the WIRE — any type: async subagents,
    /// `run_in_background` shells (a dev server, a poll loop), workflows. Fed
    /// by the stream driver's `background_tasks_changed` frames
    /// (`SessionStore::set_background_tasks`) and mirrored from
    /// `live_subagents` on the hook path. The MODE never rides on ambient
    /// tasks (holding "responding" for a background shell painted idle agents
    /// as working forever) — this count is how clients badge that work
    /// honestly instead. Additive/back-compatible: absent rows read 0.
    #[serde(default)]
    pub background_tasks: u32,
    /// What those background tasks ARE — one row per task (shell, async
    /// agent, teammate, cloud agent, workflow) with status, progress and
    /// whether a log can be read. Stream transport only (fed by the CLI's
    /// `task_*` frames, see `session::background_tasks`); PTY sessions have
    /// the count above and no list. Pure enrichment: the mode never reads it.
    /// Additive/back-compatible: omitted when empty, absent rows read empty.
    #[serde(default)]
    pub background_task_list: Vec<super::background_tasks::BackgroundTask>,
    /// Codex: the thread's persisted goal (`thread/goal/*`). Absent when the
    /// thread has none or the provider has no goals.
    #[serde(default)]
    pub goal: Option<super::codex_controls::CodexGoal>,
    /// Codex: the thread's own name (`thread/name/updated`), set by the TUI's
    /// `/rename`, its automatic title, or `sessions.rename`. The hub uses it as
    /// the label of a session nobody named in Workspacer.
    #[serde(default)]
    pub thread_name: Option<String>,
    /// Codex on Windows: `windowsSandbox/readiness`. Absent elsewhere.
    #[serde(default)]
    pub windows_sandbox: Option<super::codex_controls::WindowsSandboxStatus>,
    /// Codex with the experimental opt-in: `"plan"` or `"default"`, the
    /// collaboration mode the next GUI turn starts in. Absent when plan mode
    /// is unavailable.
    #[serde(default)]
    pub collaboration_mode: Option<String>,
    /// What the composer offers on `/` — Claude's init commands and skills,
    /// Codex's skills ([`super::slash_commands`]). Omitted when empty.
    #[serde(default)]
    pub slash_commands: Vec<super::slash_commands::SlashCommand>,
    /// Count of background subagents (async Agent/Task tool) currently running,
    /// tracked from the `SubagentStart`/`SubagentStop` hooks. While this is
    /// non-zero, a parent `Stop` does NOT idle the session — the parent's own
    /// turn can end while a subagent works on, and flipping to `Input` there
    /// would show idle mid-subagent. The real idle rides the last
    /// `SubagentStop`. Internal state-machine bookkeeping, not part of the wire
    /// snapshot (mirrors the stream driver's `bg_tasks_active`).
    #[serde(skip)]
    pub live_subagents: u32,
    /// True once the parent's own turn has ended (a `Stop` fired) while
    /// `live_subagents > 0`, so the draining `SubagentStop` knows to flip the
    /// mode to `Input`. Cleared on a new turn / session boundary.
    #[serde(skip)]
    pub parent_turn_ended: bool,
    /// When the last hook came that tells where a turn begins or ends, or a
    /// compaction begins (epoch ms); see [`super::missed_ends`].
    #[serde(skip)]
    pub(crate) heard_at: i64,
    /// The model string this session was *asked* for at spawn — the alias the
    /// caller picked (`opus[1m]`, `gpt-5-codex`), not the concrete id the
    /// provider ends up reporting. Recorded because Claude Code strips the
    /// `[1m]` marker from the `model` it writes into the transcript: without
    /// this the daemon cannot tell a 1M session from a 200k one until the
    /// session's context exceeds 200k, and every context gauge reads 5× too
    /// full until then (see `usage::Usage::resolve_window`). Updated by a live
    /// `/sessions/:id/model` switch. Additive/back-compatible: old persisted
    /// rows and every client that doesn't send a model deserialize to `None`.
    #[serde(default)]
    pub requested_model: Option<String>,
    /// Canonical durable truth for the request. Published additively alongside
    /// `requested_model`, which remains the compatibility projection older
    /// readers know. Absence means the owner never recorded a selection.
    #[serde(default)]
    pub requested_selection: Option<super::windows::ModelSelection>,
    /// Monotonic owner epoch for accepted live selections. Provider status
    /// frames carry no command id, so telemetry remains on the prior epoch
    /// until a frame is compatible with `pending_model_confirmation`.
    #[serde(skip)]
    pub model_selection_epoch: u64,
    /// Epoch of the model/window fields currently allowed through from provider
    /// telemetry. Kept separate from `model_selection_epoch` so delayed frames
    /// cannot silently inherit the newly accepted selection's provenance.
    #[serde(skip)]
    pub model_telemetry_epoch: u64,
    /// Runtime-telemetry ownership epoch used by context-health watches. It is
    /// process-local by design (watches are process-local too) and advances on
    /// every spawn/resume/provider/model boundary.
    #[serde(skip)]
    pub context_telemetry_epoch: u64,
    /// The accepted selection whose provider confirmation is still pending.
    /// Ephemeral by design; hydration may recreate the fence from durable owner
    /// truth without a schema change, but only with the same finite evidence
    /// budget as a live acceptance.
    #[serde(skip)]
    pub pending_model_confirmation: Option<super::windows::ModelSelection>,
    /// How many more incompatible provider status frames may have their
    /// model/window fields withheld. This is a frame-count bound, not a timer:
    /// every arriving status frame is evidence that the provider has advanced
    /// after the switch, even when its display name can never equal the request.
    /// Reaching zero releases the fence after suppressing that frame, so the
    /// next frame (and every later truthful divergence) is visible.
    #[serde(skip)]
    pub model_confirmation_suppressions_remaining: u8,
    /// An accepted model/provider boundary invalidates cached context display
    /// occupancy until this session receives a new runtime-correlated pair.
    /// Kept separately from the bounded model label fence: the latter must
    /// expire for truthful model divergence, while stale occupancy must not.
    #[serde(skip)]
    pub context_display_confirmation_pending: bool,
    /// The last API request a live provider frame reported (Claude stream
    /// `assistant` frames, Codex token usage), for prompt-cache warmth. Not on
    /// the wire itself: `prompt_cache` is derived from it plus the transcript
    /// fold (see [`super::prompt_cache`]).
    #[serde(skip)]
    pub last_api_request: Option<super::prompt_cache::RequestObservation>,
    /// Live provider status (delivery receipts, MCP servers, running hooks,
    /// fast mode), flattened so each is a top-level snapshot key. See
    /// [`super::provider_status`].
    #[serde(flatten)]
    pub provider_status: super::provider_status::ProviderStatus,
}

/// Now (epoch ms).
fn now_ms() -> i64 {
    (OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}

/// `transcripts` but the one `now`, each conversation once, where it is last.
pub(crate) fn all_but(transcripts: Vec<String>, now: Option<&str>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    seen.extend(now.and_then(transcript_id).map(str::to_owned));
    let mut others = transcripts;
    others.reverse();
    others.retain(|path| transcript_id(path).is_none_or(|id| seen.insert(id.to_owned())));
    others.reverse();
    others
}

/// The id of the conversation in the transcript at `path`.
pub(crate) fn transcript_id(path: &str) -> Option<&str> {
    std::path::Path::new(path).file_stem()?.to_str()
}

impl SessionState {
    pub fn new(session_id: String, cwd: Option<String>) -> Self {
        let now = OffsetDateTime::now_utc();
        Self {
            execution_engine: None,
            session_id,
            cwd,
            mode: SessionMode::Unknown,
            pending_card: None,
            pending_owner: None,
            displaced_pending: None,
            started_at: now,
            updated_at: now,
            tool_calls: 0,
            user_prompts: 0,
            first_prompt: None,
            conversation_on_record: false,
            looked_at: None,
            transport_assumed: false,
            never_written: false,
            last_event: None,
            transcript_path: None,
            earlier_transcripts: Vec::new(),
            may_be_anothers: false,
            anothers_transcript: None,
            config_root: None,
            status_line: None,
            // The un-managed PTY path is always Claude, and old persisted
            // rows predate the field: both read as the kernel default.
            provider: Provider::default(),
            transport: Transport::default(),
            permission_mode: None,
            stop_reason: None,
            plan: None,
            subagents: Vec::new(),
            compacting: false,
            previous_turn_ended_at: None,
            rested_at: None,
            last_turn: None,
            surfaced_at: None,
            replaying: false,
            reading_back: None,
            compact_asked: false,
            turn_continues: false,
            card_opened: false,
            quiet_since: None,
            interrupt_unanswered: None,
            turn: TurnFacts::default(),
            resting_until: None,
            last_compact_at: None,
            compaction_count: 0,
            background_tasks: 0,
            background_task_list: Vec::new(),
            goal: None,
            thread_name: None,
            windows_sandbox: None,
            collaboration_mode: None,
            slash_commands: Vec::new(),
            live_subagents: 0,
            cut_off_agents: (Vec::new(), 0),
            parent_turn_ended: false,
            heard_at: 0,
            requested_model: None,
            requested_selection: None,
            model_selection_epoch: 0,
            model_telemetry_epoch: 0,
            context_telemetry_epoch: 0,
            pending_model_confirmation: None,
            model_confirmation_suppressions_remaining: 0,
            context_display_confirmation_pending: false,
            last_api_request: None,
            provider_status: Default::default(),
        }
    }

    /// What the user is being asked for right now, or `None`. The single card
    /// every client renders — the displayed head of a slot that may have one
    /// more request from the other feed waiting behind it (see
    /// [`PendingOwner`]).
    pub fn pending(&self) -> Option<&Pending> {
        self.pending_card.as_ref()
    }

    /// Which feed raised the displayed card, so an answer can be routed to
    /// the feed that is actually waiting on it (see
    /// `SessionStore::submit_managed_answer`).
    pub(crate) fn pending_owner(&self) -> Option<PendingOwner> {
        self.pending_owner
    }

    /// Whether `owner` has a card on the slot, shown or displaced.
    pub(crate) fn holds_card_of(&self, owner: PendingOwner) -> bool {
        self.pending_owner == Some(owner)
            || self
                .displaced_pending
                .as_ref()
                .is_some_and(|(o, _, _)| *o == owner)
    }

    /// Apply a [`PendingWrite`] to the slot and to `mode`, and report whether
    /// anything changed (a suppressed write has nothing to broadcast).
    ///
    /// **This is the only place the pending slot is ever written.** Every
    /// rule the slot has lives here rather than at its call sites, which is
    /// the whole point: the four wedged-session bugs were all a call site
    /// forgetting a rule it had to restate by hand.
    ///
    /// * [`PendingWrite::Keep`] — refused outright while any request is
    ///   parked, mode included.
    /// * [`PendingWrite::Park`] — always applied. The other feed's card, if it
    ///   held the slot, is displaced rather than dropped; this feed's own
    ///   displaced request is superseded (each feed has one outstanding
    ///   request at a time — the drivers' FIFOs surface only their head).
    /// * [`PendingWrite::Resolve`] — releases only what the named feed owns.
    ///   With the other feed's request on the card, the card and the mode are
    ///   left untouched and only this feed's displaced request is dropped.
    ///   Releasing its own card restores the other feed's displaced request,
    ///   under the mode it was parked with, instead of the requested mode.
    /// * [`PendingWrite::Release`] — a `Resolve` scoped to one card id: a
    ///   no-op unless that exact card is still on the slot.
    #[must_use]
    pub(crate) fn write_pending(&mut self, mode: SessionMode, write: PendingWrite) -> bool {
        match write {
            // A parked request is a PAUSE: the agent is blocked on the user,
            // not working. A liveness write knows nothing about that and must
            // not speak for it.
            PendingWrite::Keep
                if self.mode == SessionMode::Approval || self.mode == SessionMode::Question =>
            {
                false
            }
            PendingWrite::Keep => {
                self.mode = mode;
                self.pending_card = None;
                self.pending_owner = None;
                self.displaced_pending = None;
                true
            }
            PendingWrite::Park(owner, pending) => {
                self.card_opened = !self
                    .pending_card
                    .as_ref()
                    .is_some_and(|held| held.is_same_card(&pending));
                if let (Some(held), Some(holder)) = (self.pending_card.take(), self.pending_owner) {
                    if holder != owner {
                        self.displaced_pending = Some((holder, held, self.mode));
                    }
                }
                // A displaced request is always the OTHER feed's — it is only
                // ever set from the card this feed just took over — so there
                // is never one of ours here to supersede.
                debug_assert!(
                    self.displaced_pending.as_ref().map(|(o, _, _)| *o) != Some(owner),
                    "a feed's own request cannot be the displaced one"
                );
                self.mode = mode;
                self.pending_card = Some(pending);
                self.pending_owner = Some(owner);
                true
            }
            PendingWrite::Resolve(owner) => {
                if matches!(self.pending_owner, Some(holder) if holder != owner) {
                    // Someone else's request is on the card. Our own block is
                    // over, so drop what we had displaced behind it — but the
                    // card, and the mode that reports it, are not ours to
                    // touch. Nothing visible changed.
                    if self.displaced_pending.as_ref().map(|(o, _, _)| *o) == Some(owner) {
                        self.displaced_pending = None;
                    }
                    return false;
                }
                self.pending_card = None;
                self.pending_owner = None;
                match self.displaced_pending.take() {
                    // The other feed is still blocked on the user: put its
                    // request back on the card instead of declaring the
                    // session free.
                    Some((holder, pending, parked_mode)) => {
                        self.mode = parked_mode;
                        self.pending_card = Some(pending);
                        self.pending_owner = Some(holder);
                    }
                    None => self.mode = mode,
                }
                true
            }
            PendingWrite::Release(owner, id) => {
                let names = |p: &Pending| p.pending_id() == Some(id.as_str());
                if self.pending_owner == Some(owner)
                    && self.pending_card.as_ref().is_some_and(names)
                {
                    return self.write_pending(mode, PendingWrite::Resolve(owner));
                }
                if self
                    .displaced_pending
                    .as_ref()
                    .is_some_and(|(o, p, _)| *o == owner && names(p))
                {
                    self.displaced_pending = None;
                }
                false
            }
        }
    }

    /// Wipe the slot — card, owner and anything displaced — without asking who
    /// owns what. Only for the paths where the session itself is over or
    /// starting fresh (session start/end, a resumed row leaving `Stopped`, the
    /// ghost sweep): every feed's block really is void, so there is nothing to
    /// preserve for anyone.
    pub(crate) fn clear_pending(&mut self) {
        self.pending_card = None;
        self.pending_owner = None;
        self.displaced_pending = None;
    }

    /// A hook moving a PTY session on (a prompt submitted, a tool finished):
    /// release the hooks' own card and take `mode` — but leave a card another
    /// feed raised. A PTY session's MCP elicitation is parked by the hook
    /// router as an [`PendingOwner::Ask`] card while its `Elicitation` hook
    /// is held open (`daemon::hook::answer_elicitation`), and the terminal
    /// keeps firing hooks meanwhile: a queued prompt's `UserPromptSubmit`, a
    /// parallel tool's `PostToolUse`. Wiping the slot then took the card off
    /// screen while the CLI still waited on its answer.
    fn release_hook_pending(&mut self, mode: SessionMode) {
        let _ = self.write_pending(mode, PendingWrite::Resolve(PendingOwner::Primary));
    }

    /// Park a request from the session's own feed (hooks, or a driver) — the
    /// [`PendingOwner::Primary`] spelling of [`PendingWrite::Park`]. Public
    /// because it is also the only honest way to build a parked fixture: with
    /// the card private, a caller cannot mint one without naming a feed.
    pub fn park_pending(&mut self, mode: SessionMode, pending: Pending) {
        let _ = self.write_pending(mode, PendingWrite::Park(PendingOwner::Primary, pending));
    }

    /// The wire `background_tasks` count for a managed (non-Claude) provider:
    /// running subagent rows plus running background-task rows (Codex
    /// background terminals). Claude keeps its own stream/hook counters.
    pub fn managed_background_count(&self) -> u32 {
        let subagents = self
            .subagents
            .iter()
            .filter(|s| s.status == SubagentStatus::Running)
            .count();
        let tasks = self
            .background_task_list
            .iter()
            .filter(|t| {
                t.is_running()
                    && !t.subagent_id.as_deref().is_some_and(|sid| {
                        self.subagents
                            .iter()
                            .any(|s| s.id == sid && s.status == SubagentStatus::Running)
                    })
            })
            .count();
        (subagents + tasks) as u32
    }

    /// Replace the subagent rows and background-task rows wholesale with a
    /// provider's own artifact view of them (Antigravity's brain directory),
    /// re-deriving the managed `background_tasks` count. Returns whether any
    /// visible field changed.
    pub fn replace_subagents_and_tasks(
        &mut self,
        subagents: Vec<SubagentInfo>,
        tasks: Vec<super::background_tasks::BackgroundTask>,
    ) -> bool {
        let mut changed = false;
        if self.subagents != subagents {
            self.subagents = subagents;
            changed = true;
        }
        if self.background_task_list != tasks {
            self.background_task_list = tasks;
            changed = true;
        }
        let next_count = self.managed_background_count();
        if self.background_tasks != next_count {
            self.background_tasks = next_count;
            changed = true;
        }
        changed
    }

    /// Close out subagent rows still marked `Running` once the parent's own
    /// turn is over, and re-derive `background_tasks` from what survives.
    /// Returns whether anything changed.
    ///
    /// Daemon-tracked subagent rows are scoped to the tool call that spawned
    /// them (`tool_use_id`; Codex's `spawnAgent` and friends), and a tool call
    /// cannot outlive the turn it was issued in — so a row still `Running`
    /// after the parent has gone back to `Input` is stale by construction: its
    /// completion frame never arrived. Nothing else ever closes it, so left
    /// alone it is a *permanent* lie — the roll-up that asks "is this agent
    /// working" (`background_tasks`, and the desktop's
    /// `sessionHasBackgroundWork`) reads a dead child as live work and the
    /// parent shows busy forever, which also means its working→idle edge never
    /// fires and a dispatched worker never reports finished.
    ///
    /// Observed live before this existed: a codex session sat at `mode: input`
    /// with `background_tasks: 1` and one `Running` row for ten minutes across
    /// four further user turns — long after the agent itself had said in
    /// conversation that the subagent was done.
    ///
    /// Closing is the self-healing direction (the same asymmetry that keeps
    /// `local_bash` out of the busy-holding set in `claude_stream.rs`): if the
    /// provider does have more to say about that agent, the next
    /// `SessionStore::apply_subagent_update` re-opens the row as `Running` and
    /// clears `completed_at`. A wrong busy never self-corrects; a wrong idle
    /// does, on the next frame.
    ///
    /// Claude rows are enrichment and detached children may outlive Input.
    /// Their own stop hook/artifact closes them, and their hook/stream counters
    /// also include background shells; neither is derived from parent Input.
    pub fn close_stale_subagents(&mut self) -> bool {
        if self.subagents.is_empty() || self.provider.is_claude() {
            return false;
        }
        let changed = self.close_subagents(OffsetDateTime::now_utc().unix_timestamp() * 1000);
        if changed {
            // Same derivation `apply_subagent_update` uses, so the wire count
            // and the rows can never disagree.
            self.background_tasks = self.managed_background_count();
        }
        changed
    }

    /// No subagent of it runs any more. Whether one seemed to.
    pub(super) fn close_subagents(&mut self, completed_at: i64) -> bool {
        let mut changed = false;
        for sub in &mut self.subagents {
            if sub.status == SubagentStatus::Running {
                sub.status = SubagentStatus::Complete;
                sub.completed_at.get_or_insert(completed_at);
                changed = true;
            }
        }
        changed
    }

    /// The Claude config root serving this session, `""` = the daemon's
    /// default. This is what keys the account-usage reading, so getting it
    /// wrong merges two logins' rate-limit gauges.
    ///
    /// Two sources, in this order, and the order is the whole point:
    ///
    /// 1. [`config_root`](Self::config_root) — what the session was actually
    ///    SPAWNED with. Robust: no amount of path canonicalization downstream
    ///    can change it, because it never came from a path.
    /// 2. the transcript path, as a fallback for sessions the daemon did not
    ///    spawn (`claudemon wrap` in a terminal that exported
    ///    `CLAUDE_CONFIG_DIR`, or a child orphaned by a restart).
    ///
    /// Source 2 is only correct while the path is un-resolved, and that is a
    /// property of the string, not something we can enforce: profile roots
    /// symlink `projects` at the shared `~/.claude/projects`, so a canonicalized
    /// path names the default account no matter which login wrote it. It used
    /// to be the ONLY source, which made every account's attribution one stray
    /// `realpath` away from silently merging. Source 1 is why it no longer is.
    ///
    /// A session with neither reads as the default root; it also has no status
    /// line yet, so nothing wrong gets patched in the interim.
    pub fn claude_config_root(&self) -> String {
        if let Some(root) = self.config_root.as_deref() {
            return super::account_usage::normalize_root(root);
        }
        self.transcript_path
            .as_deref()
            .and_then(super::account_usage::root_from_transcript)
            .map(|r| super::account_usage::normalize_root(&r))
            .unwrap_or_default()
    }

    /// Which account this session billed against, WITH its uncertainty.
    ///
    /// [`Self::claude_config_root`] must return a single `String` because it is
    /// a map key (one usage reading per account, one poll target per account),
    /// and a key cannot say "I don't know" — so it falls back to the default
    /// account, which is the right thing for a poll target and the wrong thing
    /// for a report. This is the reporting answer:
    ///
    ///   - spawn-recorded `config_root` → `Certain`, always. It came from the
    ///     spawn env, not from a path, so no amount of path resolution
    ///     downstream can change what it says.
    ///   - no stamp, a transcript path → whatever
    ///     [`account_usage::attribute_transcript`] can honestly conclude, which
    ///     is `Ambiguous` exactly when a profile shares this root's `projects`
    ///     directory.
    ///   - no stamp and no transcript → `Unknown`. A pre-v8 row or a session
    ///     the daemon did not spawn; NOT the default account.
    ///
    /// [`account_usage::attribute_transcript`]: super::account_usage::attribute_transcript
    pub fn claude_account_attribution(
        &self,
        roots: &[String],
    ) -> super::account_usage::RootAttribution {
        if let Some(root) = self.config_root.as_deref() {
            return super::account_usage::RootAttribution::Certain {
                account: super::account_usage::normalize_root(root),
            };
        }
        match self.transcript_path.as_deref() {
            Some(path) => super::account_usage::attribute_transcript(path, roots),
            None => super::account_usage::RootAttribution::Unknown,
        }
    }

    /// Claude writes the conversation to the transcript at `path` from now on.
    pub fn goes_on_in(&mut self, path: &str) {
        let before = self.transcript_path.replace(path.to_owned());
        let now = transcript_id(path);
        // What was not known for its own is left, or its Claude is in there.
        let was_anothers = std::mem::take(&mut self.may_be_anothers);
        self.anothers_transcript
            .take_if(|path| transcript_id(path) == now);
        let Some(before) = before.filter(|before| transcript_id(before) != now) else {
            return;
        };
        if !was_anothers {
            self.earlier_transcripts.push(before);
        }
        let all = std::mem::take(&mut self.earlier_transcripts);
        self.earlier_transcripts = all_but(all, Some(path));
    }

    /// Whether the session has been in the transcript at `path` all along, now
    /// that a hook names that in the middle of its conversation: it is its
    /// first, and no hook tells that it came back to it.
    fn never_left(&self, path: &str) -> bool {
        let first = self.earlier_transcripts.first();
        self.may_be_anothers
            && first.is_some_and(|first| transcript_id(first) == transcript_id(path))
    }

    /// All of its transcripts, as far as they are known, the one it is in last.
    pub fn transcripts(&self) -> impl DoubleEndedIterator<Item = &String> {
        self.earlier_transcripts.iter().chain(&self.transcript_path)
    }

    /// Whether this session should be hidden from the default session list. A
    /// session is archived once it's stopped (no process attached) and has sat
    /// idle past [`ARCHIVE_AFTER_SECONDS`]. Live or recently-active sessions are
    /// never archived; archiving is purely a display filter — the row stays in
    /// SQLite and the session remains resumable.
    pub fn is_archived(&self, now_unix: i64) -> bool {
        self.mode == SessionMode::Stopped
            && now_unix.saturating_sub(self.updated_at.unix_timestamp()) > ARCHIVE_AFTER_SECONDS
    }

    /// Whether anything on record says this session was used: a prompt or a
    /// tool call was counted, or its history holds a first prompt or a
    /// transcript copy. `false` alone proves nothing (see [`super::evidence`]).
    pub fn conversation_recorded(&self) -> bool {
        self.user_prompts > 0
            || self.tool_calls > 0
            || self.first_prompt.is_some()
            || self.conversation_on_record
    }

    /// Whether this Claude session is proven never used: nothing recorded (or
    /// only the message a failed start never read), and no transcript where
    /// its CLI writes one. Everything else, a session
    /// nothing is known about included, is kept. Other providers have no such
    /// proof and always answer `false`.
    pub fn is_unused(&self) -> bool {
        self.provider.is_claude()
            && self.never_written
            && (!self.conversation_recorded() || self.provider_status.start_failed.is_some())
    }

    /// Whether this is a stopped session the user never actually used. It has
    /// no conversation to resume, so it is hidden from the default session
    /// list like archived rows; these would otherwise pile up on login.
    pub fn is_empty_stopped(&self) -> bool {
        self.mode == SessionMode::Stopped && self.is_unused()
    }

    /// Something happened now that somebody follows.
    fn surface(&mut self) {
        match self.reading_back {
            Some(0) => {}
            Some(then) => self.surfaced_at = self.surfaced_at.max(Some(then)),
            None if self.replaying => {}
            None => self.surfaced_at = Some(now_ms()),
        }
    }

    /// When what is being noted happened (epoch ms).
    fn happened_at(&self) -> i64 {
        self.reading_back
            .filter(|then| *then > 0)
            .unwrap_or_else(now_ms)
    }

    /// The mode was `before` and may have changed: note a turn's start or
    /// end, and a card that opened.
    pub(crate) fn note_rest(&mut self, before: SessionMode) {
        if std::mem::take(&mut self.card_opened)
            && matches!(self.mode, SessionMode::Approval | SessionMode::Question)
        {
            self.surface();
        }
        let worked = super::checkpoints::is_working(before);
        if !worked {
            if super::checkpoints::is_working(self.mode) {
                self.last_turn = None;
                self.turn = TurnFacts::default();
                let past = self.replaying || self.reading_back.is_some();
                if past || !std::mem::take(&mut self.turn_continues) {
                    self.surface();
                }
            }
            return;
        }
        if !matches!(self.mode, SessionMode::Input | SessionMode::Stopped) {
            return;
        }
        self.quiet_since = None;
        self.interrupt_unanswered = None;
        let now = self.happened_at();
        self.surface();
        if self.mode == SessionMode::Input {
            self.rested_at = Some(now);
        }
        self.last_turn = Some(std::mem::take(&mut self.turn).end(now));
    }

    /// What a restarted engine should read of the last turn: one that runs
    /// now will have been cut off, if this engine never records its end.
    pub fn last_turn_on_record(&self) -> Option<TurnEnd> {
        if !super::checkpoints::is_working(self.mode) {
            return self.last_turn.clone();
        }
        Some(TurnEnd {
            outcome: TurnOutcome::Interrupted,
            reason: None,
            reply: None,
            at: (self.updated_at.unix_timestamp_nanos() / 1_000_000) as i64,
        })
    }

    /// The session was cut off mid-turn, and nothing went on with it since.
    pub fn is_interrupted(&self) -> bool {
        self.last_turn
            .as_ref()
            .is_some_and(|turn| turn.outcome == TurnOutcome::Interrupted)
    }

    /// Somebody ended the session: a failure or a cut-off turn it still
    /// showed asks nothing of anybody any more. Whether it showed one.
    pub(crate) fn settle_turn(&mut self) -> bool {
        let open = self
            .last_turn
            .as_ref()
            .is_some_and(|turn| !turn.outcome.settled());
        if open {
            self.last_turn = None;
        }
        open
    }

    /// A message reaches the agent now. At the prompt it begins a turn; the
    /// one before it is over, even if the prompt came back only just now.
    pub(crate) fn note_message(&mut self) {
        self.provider_status.prompt_suggestion = None;
        self.surface();
        self.turn_continues &= self.replaying;
        if self.mode == SessionMode::Input {
            self.previous_turn_ended_at = self.rested_at.take().or(self.previous_turn_ended_at);
        }
    }

    pub fn apply(&mut self, event: &HookEvent) {
        let before = self.mode;
        self.apply_event(event);
        self.note_rest(before);
    }

    fn apply_event(&mut self, event: &HookEvent) {
        super::claude_subagents::hook(self, event);
        // A child's tool hooks are metadata, not the parent's pending feed or
        // transcript identity. Subagent lifecycle hooks themselves name parent.
        if event.payload.get("agent_id").is_some()
            && !matches!(event.event.as_str(), "SubagentStart" | "SubagentStop")
        {
            return;
        }
        self.updated_at = OffsetDateTime::now_utc();
        // The agent is alive: what a look at the disk found no longer holds.
        if event.event != "SessionEnd" {
            self.never_written = false;
            self.looked_at = None;
        }
        self.last_event = Some(event.event.clone());
        if self.cwd.is_none() {
            self.cwd = event.cwd.clone();
        }
        // Every Claude Code hook carries `transcript_path` — capture it so the
        // transcript endpoint reads the right file regardless of id aliasing.
        if let Some(tp) = event.payload.get("transcript_path").and_then(Value::as_str) {
            let never_left = event.event != "SessionStart" && self.never_left(tp);
            // A Claude that finds no conversation to resume ends and was in none.
            let was_in_none =
                never_left && event.event == "SessionEnd" && !std::path::Path::new(tp).is_file();
            if !was_in_none {
                if never_left {
                    self.anothers_transcript = self.transcript_path.clone();
                }
                self.goes_on_in(tp);
            }
        }

        // Parse the event name into a typed enum; unrecognised events are a no-op.
        let Ok(kind) =
            serde_json::from_value::<HookEventKind>(serde_json::Value::String(event.event.clone()))
        else {
            return;
        };

        if matches!(
            kind,
            HookEventKind::SessionStart
                | HookEventKind::UserPromptSubmit
                | HookEventKind::PreCompact
                | HookEventKind::Stop
                | HookEventKind::StopFailure
        ) {
            let at = event.timestamp.unwrap_or(self.updated_at);
            self.heard_at = (at.unix_timestamp_nanos() / 1_000_000) as i64;
        }

        match kind {
            // Compacting restarts the CLI's session in the middle of a turn,
            // which goes on after it.
            HookEventKind::SessionStart
                if event.payload.get("source").and_then(Value::as_str) == Some("compact")
                    && super::checkpoints::is_working(self.mode)
                    && !self.compact_asked => {}
            HookEventKind::SessionStart => {
                self.mode = SessionMode::Input;
                self.clear_pending();
                self.live_subagents = 0;
                self.background_tasks = 0;
                self.parent_turn_ended = false;
            }
            HookEventKind::SessionEnd => {
                // Claude Code closes in order only when it is told to.
                if !self.turn.cut {
                    self.turn.stopped = true;
                    self.settle_turn();
                }
                self.mode = SessionMode::Stopped;
                self.clear_pending();
                self.live_subagents = 0;
                self.background_tasks = 0;
                self.parent_turn_ended = false;
            }

            HookEventKind::UserPromptSubmit => {
                self.user_prompts = self.user_prompts.saturating_add(1);
                self.note_message();
                self.release_hook_pending(SessionMode::Responding);
                // A fresh user turn supersedes any prior turn's background work.
                self.compacting = false;
                self.live_subagents = 0;
                self.background_tasks = 0;
                self.parent_turn_ended = false;
            }

            HookEventKind::PreToolUse => {
                self.tool_calls = self.tool_calls.saturating_add(1);
                let tool = event
                    .payload
                    .get("tool_name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if tool == "AskUserQuestion" {
                    let raw = event
                        .payload
                        .get("tool_input")
                        .cloned()
                        .unwrap_or(Value::Null);
                    let questions = raw
                        .get("questions")
                        .cloned()
                        .and_then(|v| serde_json::from_value::<Vec<PendingQuestion>>(v).ok())
                        .unwrap_or_default();
                    self.park_pending(SessionMode::Question, Pending::Question { questions, raw });
                } else if self.mode != SessionMode::Approval && self.mode != SessionMode::Question {
                    self.mode = SessionMode::Responding;
                }
            }
            HookEventKind::PostToolUse | HookEventKind::PostToolUseFailure => {
                self.release_hook_pending(SessionMode::Responding);
            }

            HookEventKind::PermissionRequest => {
                let tool = event
                    .payload
                    .get("tool_name")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let summary = event
                    .payload
                    .get("summary")
                    .or_else(|| event.payload.get("message"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let raw = Value::Object(event.payload.clone());
                self.park_pending(
                    SessionMode::Approval,
                    Pending::Approval { tool, summary, raw },
                );
            }

            HookEventKind::SubagentStart => {
                self.live_subagents = self.live_subagents.saturating_add(1);
                // Wire mirror: hook-driven (PTY) sessions have no
                // background_tasks_changed frames, so the subagent count IS
                // their live-background-work count.
                self.background_tasks = self.live_subagents;
                if self.mode != SessionMode::Approval && self.mode != SessionMode::Question {
                    self.mode = SessionMode::Responding;
                }
            }

            HookEventKind::SubagentStop => {
                self.live_subagents = self.live_subagents.saturating_sub(1);
                self.background_tasks = self.live_subagents;
                if self.mode == SessionMode::Approval || self.mode == SessionMode::Question {
                    // A picker is up — never override it.
                } else if self.live_subagents == 0 && self.parent_turn_ended {
                    // The last background subagent drained after the parent's
                    // own turn had already ended: the real idle rides in now.
                    self.parent_turn_ended = false;
                    self.mode = SessionMode::Input;
                    self.clear_pending();
                } else {
                    // Parent still working, or more subagents outstanding.
                    self.mode = SessionMode::Responding;
                }
            }

            HookEventKind::Stop => {
                if let Some(reply) = event
                    .payload
                    .get("last_assistant_message")
                    .and_then(Value::as_str)
                {
                    self.turn.reply = Some(reply.to_owned());
                }
                // No hook tells of a compaction that failed.
                self.compacting = false;
                if let Some(interrupt) = event.payload.get(super::missed_ends::MISSED) {
                    self.turn.stopped |= interrupt == true;
                    // Subagents it seemed to wait for ended unheard as well.
                    self.live_subagents = 0;
                    self.background_tasks = 0;
                    self.parent_turn_ended = false;
                }
                if self.live_subagents > 0 {
                    // The parent's own turn ended while a background subagent is
                    // still running — hold `Responding` rather than showing idle
                    // mid-subagent. The draining `SubagentStop` flips to `Input`.
                    self.parent_turn_ended = true;
                    if self.mode != SessionMode::Approval && self.mode != SessionMode::Question {
                        self.mode = SessionMode::Responding;
                    }
                } else {
                    self.mode = SessionMode::Input;
                    self.clear_pending();
                }
            }

            // The turn ended on an API error (a usage limit, a refused login,
            // an overload), which fires this instead of `Stop`.
            HookEventKind::StopFailure => {
                let text = |key: &str| {
                    let text = event.payload.get(key).and_then(Value::as_str)?.trim();
                    (!text.is_empty()).then(|| text.to_owned())
                };
                let kind = text("error");
                self.turn.kind = match kind.as_deref() {
                    Some("authentication_failed") => Some(TurnOutcome::SignIn),
                    Some("billing_error") => Some(TurnOutcome::Limit),
                    _ => None,
                };
                self.turn.fault = text("last_assistant_message")
                    .or_else(|| text("error_details"))
                    .or(kind)
                    .or_else(|| Some("the turn failed".into()));
                self.compacting = false;
                self.live_subagents = 0;
                self.background_tasks = 0;
                self.parent_turn_ended = false;
                self.mode = SessionMode::Input;
                self.clear_pending();
            }

            // Context compaction brackets: PreCompact starts it (Claude is busy
            // rewriting context, not idle), PostCompact ends it and records the
            // event so clients can badge a recently-compacted / churning session.
            HookEventKind::PreCompact => {
                self.compacting = true;
                self.compact_asked =
                    event.payload.get("trigger").and_then(Value::as_str) == Some("manual");
                if self.mode != SessionMode::Approval && self.mode != SessionMode::Question {
                    self.mode = SessionMode::Responding;
                }
            }
            HookEventKind::PostCompact => {
                self.compacting = false;
                self.last_compact_at = Some(OffsetDateTime::now_utc().unix_timestamp());
                self.compaction_count = self.compaction_count.saturating_add(1);
            }

            // The hook router parks and answers the card (`daemon::hook`);
            // the mode follows from that park, not from the event.
            HookEventKind::Notification | HookEventKind::Elicitation => {}
        }
    }
}
