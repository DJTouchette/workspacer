//! Wire and domain types, mirroring claudemon's REST API (`GET /sessions`,
//! `/sessions/:id`, `/sessions/:id/transcript`). claudemon is the source of
//! truth for a `--direct` TUI, which has no hub and so none of the hub-bus
//! capabilities the `/remote` client uses.

use std::collections::{HashMap, HashSet};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use workspacer_kernel::turn::{TurnEnd, TurnOutcome};
use workspacer_kernel::CodexAccess;
pub use workspacer_kernel::{
    HostName, ProfileId, ProjectPath, Provider, SessionId, SessionMode, SessionStatus, Transport,
};

/// `deserialize_with` for an optional field read leniently: a value of the
/// wrong type reads as absent instead of failing the whole struct. Pair it
/// with `#[serde(default)]` so a missing key is absent too. Explicit `null` is
/// absent as well.
pub(crate) fn lenient<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

// TWIN: `DRIFT_TOLERANCE` in desktop modelContextWindows.ts and the
// numerator/denominator pair in claudemon session/windows.rs.
const CONTEXT_WINDOW_DRIFT_TOLERANCE_NUM: u64 = 102;
const CONTEXT_WINDOW_DRIFT_TOLERANCE_DEN: u64 = 100;

/// Token/cost/context usage for a session, as returned by claudemon's
/// `GET /sessions` (and `GET /sessions/:id`) in the additive `usage` field.
/// Fields are optional so older daemon versions that omit the block still
/// deserialize cleanly.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Usage {
    pub model: Option<String>,
    /// Input side of the latest turn — a point-in-time view of context fullness.
    #[serde(default)]
    pub context_tokens: u64,
    /// The session's context window, in tokens. `None` is the daemon saying it
    /// does NOT KNOW — a provider that reports no window, a model no table
    /// covers, or a turn-1 stream session that has not spoken yet. It is not
    /// zero, and it must never be rendered as a guess: every readout below
    /// omits the percentage rather than draw a bar against an invented
    /// denominator.
    ///
    /// `serde(default)` is load-bearing for VERSION SKEW, not just tidiness.
    /// A newer claudemon omits the key entirely when the window is unknown
    /// (`skip_serializing_if` on the Rust twin, `Usage::context_limit`), and a
    /// required `u64` here would fail the WHOLE `Usage` deserialize on the
    /// missing key — losing model, cost and tokens with it, not merely the
    /// window. An older daemon still sends a number and deserializes as before.
    #[serde(default)]
    pub context_limit: Option<u64>,
    /// Cumulative cost (USD) for the session.
    #[serde(default)]
    pub cost_usd: f64,
    /// `cost_usd` without the price guessed for models that have none known;
    /// sent only for a session that used one.
    #[serde(default)]
    pub priced_cost_usd: Option<f64>,
    /// Fresh / cache-write / cache-read split of the prompt side, cumulative.
    /// Absent when the provider reported no cache fields. That is "not
    /// reported", not "nothing was cached", so the detail pane omits the line
    /// rather than printing zeros.
    #[serde(default)]
    pub cache: Option<CacheSplit>,
}

/// The canonical model request its OWNER recorded for a session: the model
/// identity, and the context window asked for with it. Mirrors
/// `ModelSelection` in services/claudemon/src/session/windows.rs.
///
/// Both fields are optional and both are read by presence, because the pair is
/// the daemon's claim and this client only relays it. `model: Some, window:
/// None` is a real, common state — an identity was pinned and no window was
/// resolved for it yet — and it must stay distinguishable from a window this
/// client made up. The `contextWindow` alias absorbs the hub's camelCase
/// projection of the same fact.
/// Both halves are carried, neither is rendered yet: what a session is MEASURED
/// against is the resolved window (see [`Agent::owner_context_window`]), and the
/// request is the other half of the story a client needs before it can ever show
/// the two disagreeing. Relaying it faithfully now is what makes that possible
/// without another wire change.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RequestedSelection {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default, alias = "contextWindow")]
    pub context_window: Option<u64>,
}

/// The prompt-cache split claudemon carries on `usage.cache`. Mirrors
/// `CacheSplit` in services/claudemon/src/session/usage.rs, field for field.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub struct CacheSplit {
    #[serde(default)]
    pub fresh: u64,
    #[serde(default)]
    pub write: u64,
    #[serde(default)]
    pub read: u64,
}

/// Claude's authoritative statusLine telemetry, streamed from claudemon's
/// `/statusline/stream`. Every field is optional (Claude omits some, and
/// rate-limit data only exists for Pro/Max accounts). Preferred over the
/// transcript-derived [`Usage`] when present — see [`derive_stats`].
#[derive(Debug, Clone, Default, Deserialize)]
pub struct StatusLine {
    #[serde(default)]
    pub model_display: Option<String>,
    /// `context_window.used_percentage` (0–100).
    #[serde(default)]
    pub context_used_pct: Option<f64>,
    /// The denominator behind `context_used_pct`, when the provider reports
    /// one. Additive and optional so older daemon and peer payloads remain
    /// wire-compatible. The pair is rejected together when observed usage has
    /// disproved this window; see [`derive_stats`].
    #[serde(default)]
    pub context_window_size: Option<u64>,
    /// Explicitly says a window is known but current-request occupancy is not.
    /// The camelCase alias covers Hub compatibility snapshots.
    #[serde(default, alias = "contextUsageState")]
    pub context_usage_state: Option<String>,
    /// Claude's own authoritative session cost.
    #[serde(default)]
    pub cost_usd: Option<f64>,
    /// Cumulative input tokens, when the provider reports them.
    #[serde(default)]
    pub total_input_tokens: Option<u64>,
    /// The cache-read subset of `total_input_tokens`. Codex reports it; Claude's
    /// statusLine does not, and there the itemized [`Usage::cache`] is the
    /// source instead.
    #[serde(default)]
    pub cached_input_tokens: Option<u64>,
    /// 5h rate-limit window used %, 0–100 (Pro/Max only).
    #[serde(default)]
    pub five_hour_pct: Option<f64>,
    /// The 5h window's length in minutes. Codex reports its own figure per
    /// window; Claude's is stamped from the window's name. Absent when nothing
    /// reported one, in which case the slot's short name stands in.
    #[serde(default)]
    pub five_hour_window_minutes: Option<u64>,
    /// 7d rate-limit window used %, 0–100 (Pro/Max only).
    #[serde(default)]
    pub seven_day_pct: Option<f64>,
    /// The weekly window's length in minutes.
    #[serde(default)]
    pub seven_day_window_minutes: Option<u64>,
    /// Monthly overage/credit window used %, 0–100 (Claude stream `overage`).
    #[serde(default)]
    pub monthly_pct: Option<f64>,
    /// The monthly window's length in minutes. No source reports one today.
    #[serde(default)]
    pub monthly_window_minutes: Option<u64>,
    /// Human warning when a window crosses its threshold (stream only).
    #[serde(default)]
    pub rate_limit_warning: Option<String>,
    /// Monthly overage disabled for lack of credits (stream only).
    #[serde(default)]
    pub overage_out_of_credits: Option<bool>,
}

/// Model / context-% / cost for a session, resolving claudemon's authoritative
/// statusLine first and falling back to transcript-derived [`Usage`] — the
/// terminal analogue of the desktop `deriveSessionStats` precedence.
#[derive(Debug, Default, Clone)]
pub struct DerivedStats {
    pub model: Option<String>,
    pub context_pct: Option<f64>,
    pub context_waiting: bool,
    pub cost: Option<f64>,
    /// Tokens on a model without a known price come on top of `cost`.
    pub unpriced: bool,
}

impl DerivedStats {
    /// "$1.50", "$1.50 + unpriced", or "unpriced" when no part has a known
    /// price; `None` before any usage.
    pub fn cost_label(&self) -> Option<String> {
        cost_label(self.cost, self.unpriced)
    }
}

pub fn cost_label(cost: Option<f64>, unpriced: bool) -> Option<String> {
    match (cost, unpriced) {
        (Some(cost), true) => Some(format!("${cost:.2} + unpriced")),
        (Some(cost), false) => Some(format!("${cost:.2}")),
        (None, true) => Some("unpriced".into()),
        (None, false) => None,
    }
}

/// Compact token count: `142k`, `1.2M`, `12M`. Mirrors the desktop's
/// `fmtTokens` so the same session reads the same in both clients.
pub fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        let m = n as f64 / 1_000_000.0;
        return if n >= 10_000_000 {
            format!("{m:.0}M")
        } else {
            format!("{m:.1}M")
        };
    }
    if n >= 1_000 {
        let k = (n as f64 / 1_000.0).round() as u64;
        // 999_500..=999_999 rounds to 1000k; carry it to M like the twin does.
        if k >= 1_000 {
            return "1.0M".to_string();
        }
        return format!("{k}k");
    }
    n.to_string()
}

/// A session's prompt-cache split, as a client should render it.
///
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheReport {
    /// Prompt tokens processed fresh.
    pub fresh: u64,
    /// Prompt tokens written into the cache. `None` when the provider counts
    /// cache reads but never itemizes writes. Codex reports a cached subset of
    /// its input and nothing at all about writes, and a 0 there would claim it
    /// wrote nothing.
    pub write: Option<u64>,
    /// Prompt tokens served back from the cache.
    pub read: u64,
}

impl CacheReport {
    /// Prompt tokens across every tier the provider reported.
    pub fn total(&self) -> u64 {
        self.fresh + self.write.unwrap_or(0) + self.read
    }

    /// Share of the prompt served from cache, 0-100. `None` when the reported
    /// tiers sum to zero. A hit rate over an empty prompt is not 0%, it is
    /// undefined, and printing 0% would read as a cache that never hit.
    pub fn hit_rate_pct(&self) -> Option<f64> {
        let total = self.total();
        (total > 0).then_some(self.read as f64 / total as f64 * 100.0)
    }
}

/// The prompt-cache split for a session, from whichever source actually has it.
///
/// Claude's itemized transcript split wins: it is the only source that separates
/// writes from reads. Codex has no such itemization, but its status line does
/// carry a cache-read subset of the cumulative input, which is enough for the
/// fresh/read halves. `None` when neither source reported anything, so callers
/// omit the readout rather than draw an all-zero one.
pub fn cache_report(agent: &Agent, sl: Option<&StatusLine>) -> Option<CacheReport> {
    if let Some(c) = agent.usage.as_ref().and_then(|u| u.cache) {
        return Some(CacheReport {
            fresh: c.fresh,
            write: Some(c.write),
            read: c.read,
        });
    }
    let sl = sl?;
    let (input, cached) = (sl.total_input_tokens?, sl.cached_input_tokens?);
    Some(CacheReport {
        fresh: input.saturating_sub(cached),
        write: None,
        read: cached.min(input),
    })
}

pub fn derive_stats(agent: &Agent, sl: Option<&StatusLine>) -> DerivedStats {
    let model = sl
        .and_then(|s| s.model_display.clone())
        .or_else(|| agent.usage.as_ref().and_then(|u| u.model.clone()));
    let usage_pct = || {
        let limit = agent.owner_context_window()?;
        agent.usage.as_ref().and_then(|u| {
            (limit > 0 && u.context_tokens > 0)
                .then_some(u.context_tokens as f64 / limit as f64 * 100.0)
        })
    };
    // TWIN: DRIFT_TOLERANCE in modelContextWindows.ts and the desktop
    // `deriveSessionStats` / `busContextLimit` consumers. A status percentage
    // and its denominator are one claim. If the session demonstrably holds
    // more than that denominator (past the same 2% rounding tolerance), reject
    // both and use only the daemon's already-resolved usage window. Do not
    // infer 1M from occupancy: a missing resolved limit stays unknown.
    let held = agent.usage.as_ref().map(|u| u.context_tokens).unwrap_or(0);
    let status_window_disproved = sl
        .and_then(|s| s.context_window_size)
        .filter(|window| *window > 0)
        .is_some_and(|window| {
            held > window.saturating_mul(CONTEXT_WINDOW_DRIFT_TOLERANCE_NUM)
                / CONTEXT_WINDOW_DRIFT_TOLERANCE_DEN
        });
    let context_waiting = sl.is_some_and(|s| {
        s.context_usage_state.as_deref() == Some("waiting_for_runtime_usage")
            || s.context_usage_state.as_deref() == Some("waitingForRuntimeUsage")
    });
    let context_pct = if context_waiting {
        None
    } else if status_window_disproved {
        usage_pct()
    } else {
        sl.and_then(|s| s.context_used_pct).or_else(usage_pct)
    };
    let priced = agent.usage.as_ref().and_then(|u| u.priced_cost_usd);
    let cost = priced
        .or_else(|| sl.and_then(|s| s.cost_usd))
        .filter(|c| *c > 0.0)
        .or_else(|| {
            agent
                .usage
                .as_ref()
                .filter(|_| priced.is_none())
                .map(|u| u.cost_usd)
                .filter(|c| *c > 0.0)
        });
    // Claude's cost comes with its transcript; another provider's tokens
    // without a cost have no known price.
    let uncosted = cost.is_none()
        && !matches!(agent.provider.as_str(), "" | "claude")
        && sl.is_some_and(|s| s.total_input_tokens.unwrap_or(0) > 0);
    DerivedStats {
        model,
        context_pct,
        context_waiting,
        cost,
        unpriced: priced.is_some() || uncosted,
    }
}

/// Read-only host projection. Missing metadata means an old peer, not readiness.
// Preserve the complete wire projection; the TUI currently checks its presence.
#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize)]
pub struct ExecutionEngineMetadata {
    pub id: String,
    pub api_version: u32,
    pub implementation_version: String,
    pub generation: u64,
    pub readiness: String,
}

/// A turn end this build cannot read is one it was not told about.
fn last_turn<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Option<TurnEnd>, D::Error> {
    let value = serde_json::Value::deserialize(from)?;
    Ok(TurnEnd::read(&value))
}

/// One live session, as returned by claudemon's `GET /sessions`.
#[derive(Debug, Clone, Deserialize)]
pub struct Agent {
    #[serde(default, alias = "executionEngine")]
    pub execution_engine: Option<ExecutionEngineMetadata>,
    pub session_id: SessionId,
    /// The directory the session runs in: its Project path.
    #[serde(default)]
    pub cwd: Option<ProjectPath>,
    /// Which agent backend owns this session, straight from claudemon's session
    /// list (`"claude"` | `"codex"` | `"copilot"` | `"opencode"` | `"pi"` | …).
    /// Authoritative over the TUI's local managed-spawn map — see
    /// [`App::provider_for`]. Absent means Claude (the kernel default, matching
    /// claudemon's own `default_provider`), so older daemons deserialize
    /// unchanged; an id this build does not know is kept as
    /// [`Provider::Unknown`].
    #[serde(default)]
    pub provider: Provider,
    /// How the daemon talks to the session: `"pty"` (a real terminal we can
    /// stream and type into) or `"stream"` (a headless stream-json adapter —
    /// no PTY exists, so the TUI renders the transcript only). Absent means
    /// PTY (the kernel default), so older daemons deserialize unchanged.
    #[serde(default)]
    pub transport: Transport,
    /// Set when nothing recorded the transport and `transport` is only the
    /// daemon's default, so a respawn must not take it as the session's own.
    #[serde(default)]
    pub transport_assumed: bool,
    /// The current session mode (claudemon's `SessionMode`). Defaults to
    /// [`SessionMode::Unknown`] when the field is absent, and lands in
    /// [`SessionMode::Other`] for unrecognised values so deserialization never
    /// fails on future daemon versions.
    #[serde(default)]
    pub mode: SessionMode,
    /// What Claude is blocked on, if anything. `skip_deserializing` on the
    /// daemon means it can be absent; we tolerate that.
    #[serde(default)]
    pub pending: Option<Pending>,
    #[serde(default)]
    pub tool_calls: u64,
    #[serde(default)]
    pub last_event: Option<String>,
    /// Claude's transcript file for this session. Minus its `.jsonl` suffix this
    /// is the session's artifact directory, where its workflow progress is
    /// written (see [`crate::runs`]).
    #[serde(default)]
    pub transcript_path: Option<String>,
    /// Token/cost/context/model as returned by claudemon's `/sessions` response.
    /// Absent when the daemon hasn't computed it yet (no assistant turns).
    #[serde(default)]
    pub usage: Option<Usage>,
    /// What the session's OWNER (the daemon running it) recorded as the model
    /// request: the identity, and the context window asked for alongside it.
    /// Absent on every row from a daemon that predates the field, and absent
    /// when nobody pinned a selection — which is why it is an `Option` of a
    /// struct whose own window is an `Option` too. This client never fills in
    /// either half: an unresolved window here means the owner resolved none,
    /// not 200k.
    ///
    /// Two spellings reach this client and both are the same fact: claudemon's
    /// own `requested_selection` (a direct `GET /sessions` row) and the hub's
    /// `requestedSelection` projection (a bus row, local or federated). The
    /// alias is what lets one struct read both, so a row cannot arrive with the
    /// selection silently dropped just because it came the other way round.
    #[serde(default, alias = "requestedSelection")]
    pub requested_selection: Option<RequestedSelection>,
    /// The window the owner's resolver settled on, in tokens — the same number
    /// behind [`Usage::context_limit`], published in its own right so a row
    /// carrying no usage block yet still says what the session is measured
    /// against. DISPLAY ONLY: a denominator, never evidence about what the
    /// provider claimed. When the provider's own status pair contradicts the
    /// tokens actually held, that contradiction is still settled against the
    /// RAW provider claim (see [`derive_stats`]), never against this.
    ///
    /// Aliased like the selection above, for the same reason: `GET /sessions`
    /// spells it `resolved_context_window`, the hub's projection spells it
    /// `resolvedContextWindow`.
    #[serde(default, alias = "resolvedContextWindow")]
    pub resolved_context_window: Option<u64>,
    /// Unix ms a Codex Persistent-mode turn is resting until (its `sleep`
    /// tool: waiting between checks, spending no tokens). Still mid-turn.
    #[serde(default, alias = "restingUntil")]
    pub resting_until: Option<i64>,
    /// The permission mode the engine says the session is in. An engine that
    /// says it for a Codex session knows every [`CodexAccess`] level; an older
    /// one says nothing there.
    #[serde(default, deserialize_with = "lenient")]
    pub permission_mode: Option<String>,
    /// The mode the hub has recorded for it: the last switch, else its launch.
    #[serde(skip)]
    pub recorded_mode: Option<String>,
    /// How its last turn ended; absent while one runs, and from an older
    /// daemon.
    #[serde(default, alias = "lastTurn", deserialize_with = "last_turn")]
    pub last_turn: Option<TurnEnd>,
    /// The provider's own subagents, and the tasks left running when a turn
    /// ended: what tells one that handed its work on from one that is done.
    #[serde(default, deserialize_with = "lenient")]
    pub subagents: Option<Vec<Child>>,
    #[serde(default, deserialize_with = "lenient")]
    pub background_task_list: Option<Vec<Child>>,
    /// Unix ms since which a turn has shown no sign of life; absent while it
    /// does.
    #[serde(default, alias = "quietSince")]
    pub quiet_since: Option<i64>,
    /// The site its browser waits to have allowed (`browserAsk`), which only
    /// the hub knows and the desktop app answers.
    #[serde(skip)]
    pub site: Option<String>,
    /// Why the hub does not send the messages in its queue, and how many: it
    /// waits for the user's word (`queuePaused`).
    #[serde(skip)]
    pub held: Option<String>,
    /// Peer hub this session lives on (federation). `None` — the overwhelmingly
    /// common case, and everything claudemon returns — means local. Remote rows
    /// are built from hub-stamped `sessions.snapshot` events / `sessions.snapshots`
    /// seeds (see `crate::federation`), never from claudemon, so this field
    /// deserializes to `None` on every claudemon payload.
    #[serde(default)]
    pub hub: Option<HostName>,
    /// True while this remote session's hub is unreachable: the row is kept as
    /// a tombstone ("hub offline") with actions disabled, rather than silently
    /// vanishing — which would read as "my agent died". Always false for local.
    #[serde(default)]
    pub hub_offline: bool,
    /// The session's own display label, when its home hub assigned one (the
    /// desktop snapshot's `label`). Used for remote rows, where the cwd names a
    /// filesystem on another machine.
    #[serde(default)]
    pub label: Option<String>,
    /// True for a state-only remote row (`sparse: true` on the wire): the
    /// headless brain's compat rows and the desktop's stopped layout-ghosts.
    /// Live status without the desktop's enrichment — folded OVER a richer row
    /// instead of replacing it (see `crate::federation::fold_row`), and the UI
    /// degrades gracefully where data is missing (no label → cwd-derived name,
    /// as everywhere else). Never set on claudemon payloads, so always false
    /// for local sessions.
    #[serde(default)]
    pub sparse: bool,
    /// The hub's roster marks this row Starting (`starting: true`, see
    /// docs/session-roster.md): spawned or resuming, no first event yet. Read
    /// off remote snapshot rows only; claudemon payloads never carry it.
    #[serde(default)]
    pub starting: bool,
    /// The hub marks its Lookout's (the user's assistant's) own session
    /// `lookout: true`. On a remote row it is the linked machine's
    /// assistant, which that hub only lets this TUI read (see
    /// [`Agent::read_only_here`]). Read off remote snapshot rows only.
    #[serde(default)]
    pub lookout: bool,
    /// Stopped, and its id is still in the hub's shared open set
    /// (`sessionOpen`): its app closed rather than it being ended, so it is
    /// Paused and resumable. Set by the fleet fold; a linked machine's row
    /// says it itself.
    #[serde(skip)]
    pub paused: bool,
    /// The session that started this one, on the same machine. Known by hubs.
    #[serde(default, alias = "parentSessionId")]
    pub parent: Option<SessionId>,
    /// How far under listed parents its row sits. Set when a list is made.
    #[serde(skip)]
    pub depth: usize,
    /// What the row brought of [`App::status_lines`], for a session whose
    /// live line has yet to arrive.
    #[serde(default, deserialize_with = "lenient")]
    pub status_line: Option<StatusLine>,
    /// A launch this client showed early that failed or was not answered
    /// in time: what its row reads instead of its state (see
    /// `crate::app::LaunchFailure::label`). Set by the fleet fold only.
    #[serde(skip)]
    pub launch_failed: Option<&'static str>,
}

/// A subagent or background task of a session, as far as it is read here.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Child {
    #[serde(deserialize_with = "text")]
    pub id: String,
    #[serde(rename = "type", deserialize_with = "text")]
    pub agent_type: String,
    #[serde(deserialize_with = "text")]
    pub description: String,
    #[serde(deserialize_with = "text")]
    pub last_tool_name: String,
    #[serde(deserialize_with = "text")]
    pub status: String,
    #[serde(deserialize_with = "text")]
    pub task_type: String,
}

impl Child {
    /// A background task that is an agent, and not over.
    pub fn is_agent_at_work(&self) -> bool {
        matches!(
            self.task_type.as_str(),
            "local_agent" | "in_process_teammate" | "remote_agent" | "local_workflow"
        ) && !matches!(
            self.status.trim(),
            "completed" | "failed" | "killed" | "stopped"
        )
    }
}

/// A text; anything else reads as none.
fn text<'de, D: Deserializer<'de>>(from: D) -> Result<String, D::Error> {
    Ok(lenient(from)?.unwrap_or_default())
}

/// Whatever Claude is waiting on, tagged by `kind` (matches claudemon's enum).
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Pending {
    Approval {
        #[serde(default)]
        tool: Option<String>,
        /// The raw permission-request hook payload, shown so the user can see
        /// exactly what the tool would do before approving.
        #[serde(default)]
        raw: Value,
        /// The card's id, from a hub's snapshot; the engine has it in `raw`.
        #[serde(default)]
        request: Option<String>,
    },
    Question {
        #[serde(default)]
        questions: Vec<Question>,
    },
}

#[derive(Debug, Clone, Deserialize)]
pub struct Question {
    #[serde(default)]
    pub question: String,
    #[serde(default)]
    pub header: Option<String>,
    #[serde(default)]
    pub multi_select: bool,
    #[serde(default)]
    pub options: Vec<QuestionOption>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct QuestionOption {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
}

/// A content fingerprint of a pending question set, so stepper state
/// ([`crate::app::QuestionFlow`]) can detect when the set it tracks was
/// superseded by a *different* set of the same length — length alone would
/// silently carry old answers over to questions the user never saw.
pub fn question_fingerprint(qs: &[Question]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for q in qs {
        q.question.hash(&mut h);
        q.header.hash(&mut h);
        q.multi_select.hash(&mut h);
        for o in &q.options {
            o.label.hash(&mut h);
        }
        // Separator so option/question boundaries can't alias.
        u8::MAX.hash(&mut h);
    }
    h.finish()
}

/// A Codex access level as this client words it.
pub fn access_word(level: CodexAccess) -> &'static str {
    match level {
        CodexAccess::ReadOnly => "read only",
        CodexAccess::Workspace => "own folder only",
        CodexAccess::Ask | CodexAccess::Full => level.as_str(),
    }
}

impl Agent {
    /// What this Codex session may do without asking, where anything says so.
    /// A level from a newer release reads as the least one.
    pub fn codex_access(&self) -> Option<CodexAccess> {
        let mode = self
            .permission_mode
            .as_deref()
            .or(self.recorded_mode.as_deref())
            .filter(|mode| !mode.is_empty())?;
        (self.provider == Provider::Codex).then(|| CodexAccess::read(mode))
    }

    /// Note a switch the daemon confirmed, ahead of the next read of the row.
    pub fn note_mode(&mut self, mode: &str) {
        for known in [&mut self.permission_mode, &mut self.recorded_mode] {
            if known.is_some() {
                *known = Some(mode.to_string());
            }
        }
    }

    /// A linked machine's Lookout (its assistant): that hub refuses every
    /// control sent over the link, since the link cannot tell the user from
    /// that machine's agents, so this TUI only reads it.
    pub fn read_only_here(&self) -> bool {
        self.lookout && self.hub.is_some()
    }

    /// Why this session is read-only here ([`Agent::read_only_here`], or the
    /// row of a subagent's chat).
    pub fn read_only_notice(&self) -> Option<String> {
        if crate::app::subagent(self.session_id.as_str()).is_some() {
            return Some("A subagent takes its instructions from its parent session.".into());
        }
        let hub = self.hub.as_ref().filter(|_| self.read_only_here())?;
        let name = self
            .label
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or("The assistant");
        Some(format!(
            "{name} on {} is read-only here. Talk to it on that machine, or ask your assistant to tell it.",
            hub.as_str()
        ))
    }

    /// The mode's wire name; any mode this build does not recognise reads
    /// `other`.
    pub fn state(&self) -> &str {
        match &self.mode {
            SessionMode::Other(_) => "other",
            known => known.as_str(),
        }
    }

    /// The state as shown to the user: [`Agent::state`], except that a paused
    /// session reads `paused` and a starting one `starting`. Logic compares
    /// against `state()`; only renderers and the filter use this.
    pub fn display_state(&self) -> &str {
        if let Some(failed) = self.launch_failed {
            failed
        } else if let Some(word) = self.unfinished() {
            word
        } else if self.is_stopped() && self.paused {
            "paused"
        } else if !self.is_stopped() && self.starting {
            "starting"
        } else if self.is_resting() {
            "resting"
        } else if self.waits_for_site() {
            "needs site"
        } else if self.is_busy() && self.quiet_since.is_some() {
            "no activity"
        } else {
            self.state()
        }
    }

    /// The word for a turn that did not finish, while nothing newer runs. One
    /// the user stopped is waiting for input like any other here: `stopped`
    /// already names a session that is over.
    pub fn unfinished(&self) -> Option<&'static str> {
        if !self.is_stopped() && self.mode != SessionMode::Input {
            return None;
        }
        match self.last_turn.as_ref()?.outcome {
            TurnOutcome::Failed | TurnOutcome::SignIn => Some("failed"),
            TurnOutcome::Limit => Some("limit"),
            TurnOutcome::Interrupted => Some("interrupted"),
            TurnOutcome::Blocked => Some("blocked"),
            TurnOutcome::Finished | TurnOutcome::Stopped => None,
        }
    }

    /// Mid-turn and waiting between checks (Codex Persistent mode's `sleep`),
    /// with the wake time still ahead.
    pub fn is_resting(&self) -> bool {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        self.mode == SessionMode::Responding && self.resting_until.is_some_and(|t| t > now_ms)
    }

    /// True when the agent cannot go on without the user: an approval (of a
    /// site too) or a question. One that finished its turn waits for nothing.
    pub fn is_waiting(&self) -> bool {
        matches!(self.mode, SessionMode::Approval | SessionMode::Question) || self.waits_for_site()
    }

    /// Its browser holds a page until the user allows the site.
    fn waits_for_site(&self) -> bool {
        self.is_busy() && self.site.is_some()
    }

    /// The window to MEASURE this session's context against, in tokens, or
    /// `None` when nothing resolved one.
    ///
    /// The dedicated `resolved_context_window` first, then the compatibility
    /// `usage.context_limit`. Both come from the OWNER; neither is inferred
    /// here. The dedicated fact must win because a sparse live event can carry
    /// a newer resolution while [`crate::federation::fold_row`] deliberately
    /// retains the previous rich usage block. Reversing the order makes the
    /// stale compatibility value hide the fresher canonical one.
    ///
    /// Deliberately NOT a source of truth about the provider: this is only ever
    /// a denominator for display. The request (`requested_selection`) is what
    /// was asked for and can differ; the status line's own window is raw
    /// provider evidence and stays authoritative for the contradiction check in
    /// [`derive_stats`].
    pub fn owner_context_window(&self) -> Option<u64> {
        self.resolved_context_window
            .or_else(|| self.usage.as_ref().and_then(|u| u.context_limit))
            .filter(|w| *w > 0)
    }

    /// True when this session belongs to a peer hub (federation) rather than
    /// the local claudemon.
    pub fn is_remote(&self) -> bool {
        self.hub.is_some()
    }

    /// [`Agent::is_waiting`], minus tombstones: a session whose hub is offline can't be
    /// acted on, so it must not count toward "needs you" or be a `m`-jump stop.
    pub fn needs_you(&self) -> bool {
        self.is_waiting() && !self.hub_offline
    }

    /// True when the agent is actively producing a turn.
    pub fn is_busy(&self) -> bool {
        self.mode.is_responding()
    }

    /// The model that was asked for, as a launch spells it.
    pub fn chosen_model(&self) -> Option<String> {
        let chosen = self.requested_selection.as_ref()?;
        let model = chosen.model.as_deref()?.trim();
        let long = self.provider == "claude" && chosen.context_window == Some(1_000_000);
        (!model.is_empty()).then(|| format!("{model}{}", if long { "[1m]" } else { "" }))
    }

    /// True when the session has ended.
    pub fn is_stopped(&self) -> bool {
        self.mode.is_stopped()
    }

    /// True for headless stream-transport sessions — no PTY exists to attach,
    /// so the chat view is transcript-only.
    pub fn is_stream(&self) -> bool {
        self.transport.is_stream()
    }

    pub fn cwd_str(&self) -> &str {
        self.cwd.as_ref().map_or("", ProjectPath::as_str)
    }

    /// Last path segments of the cwd — what the sidebar shows as a name.
    pub fn short_cwd(&self) -> String {
        let cwd = self.cwd_str();
        if cwd.is_empty() {
            return "(session)".into();
        }
        let parts: Vec<&str> = cwd.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
        if parts.len() <= 2 {
            cwd.to_string()
        } else {
            format!("…/{}", parts[parts.len() - 2..].join("/"))
        }
    }

    /// The pending approval as `(tool name, raw hook input)`, if any.
    pub fn approval(&self) -> Option<(&str, &Value)> {
        match &self.pending {
            Some(Pending::Approval { tool, raw, .. }) => {
                Some((tool.as_deref().unwrap_or("tool"), raw))
            }
            _ => None,
        }
    }

    /// The id of the approval on screen, sent back with the answer so that it
    /// never lands on the one behind it.
    pub fn approval_id(&self) -> Option<&str> {
        match &self.pending {
            Some(Pending::Approval { raw, request, .. }) => {
                { request.as_deref() }.or_else(|| raw.get("pending_id")?.as_str())
            }
            _ => None,
        }
    }

    /// What the tool waiting for approval would run on.
    pub fn approval_input(&self) -> Option<&Value> {
        let (_, raw) = self.approval()?;
        let input = raw.get("tool_input").or_else(|| raw.get("input"));
        Some(input.unwrap_or(raw))
    }

    /// The plan waiting for approval (`ExitPlanMode`), as the agent wrote it.
    pub fn waiting_plan(&self) -> Option<&str> {
        let (tool, _) = self.approval()?;
        let input = self.approval_input()?;
        (tool == "ExitPlanMode")
            .then(|| input.get("plan")?.as_str())
            .flatten()
            .map(str::trim)
            .filter(|plan| !plan.is_empty())
    }

    pub fn questions(&self) -> Option<&[Question]> {
        match &self.pending {
            Some(Pending::Question { questions, .. }) => Some(questions),
            _ => None,
        }
    }

    pub fn has_question(&self) -> bool {
        self.questions().is_some_and(|q| !q.is_empty())
    }
}

/// A rendered transcript turn — a role plus its text/tool parts, after the
/// noise (tool results, thinking, system reminders) has been filtered out.
#[derive(Debug, Clone)]
pub struct Turn {
    pub role: Role,
    /// The agent that wrote a user turn; `None` when the user did.
    pub from: Option<String>,
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Text(String),
    /// A tool call. `result` is the (truncated) tool output once it lands,
    /// prefixed with `error: ` when the tool failed. `edits` carries the
    /// `(old_string, new_string)` pairs of an Edit/MultiEdit call so the
    /// renderer can show a compact colored diff under the row.
    Tool {
        name: String,
        summary: String,
        result: Option<String>,
        edits: Vec<(String, String)>,
    },
    /// What was made or attached beside what is said: a board, a pull request.
    Item(ItemLine),
}

/// The one line of a board, pull request, ticket or agent of the chat. All of
/// it is plain text: agents and other sites write the titles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemLine {
    /// What it is, short enough to survive a narrow pane: `board v2`.
    pub what: String,
    /// Empty when nobody gave one.
    pub title: String,
    /// Its web address, for the terminal to link.
    pub url: Option<String>,
}

impl ItemLine {
    /// `None` for every other kind, and for a pull request or ticket that was
    /// only mentioned.
    fn of(item: &Value) -> Option<Self> {
        let text = |key: &str| crate::alerts::plain(item[key].as_str().unwrap_or_default());
        let named = |key: &str| Some(text(key)).filter(|name| !name.is_empty());
        let action = || match item["action"].as_str() {
            Some(action @ ("created" | "attached")) => Some(action),
            _ => None,
        };
        let (what, title) = match item["kind"].as_str()? {
            "board" => {
                let revision = item["revision"].as_u64().map(|n| format!(" v{n}"));
                let what = format!("board{}", revision.unwrap_or_default());
                (what, text("title"))
            }
            "pull_request" => {
                let (repo, number) = (named("repo")?, item["number"].as_u64()?);
                let what = format!("pull request {} · {repo}#{number}", action()?);
                (what, text("title"))
            }
            "ticket" => {
                let what = format!("ticket {} · {}", action()?, named("key")?);
                (what, text("title"))
            }
            "agent" => {
                let what = format!("{} agent", text("provider"));
                (what.trim_start().to_owned(), text("label"))
            }
            _ => return None,
        };
        let url = item["link"]["target"].as_str().filter(|url| {
            item["link"]["open"] == "url"
                && (url.starts_with("https://") || url.starts_with("http://"))
                // Cleaned it would be another address.
                && !url.contains(' ')
                && crate::alerts::plain(url) == **url
        });
        Some(Self {
            what,
            title,
            url: url.map(str::to_owned),
        })
    }

    /// One thing told twice, after a reconnect say, has one key. A new
    /// revision of a board and a stronger action are told for themselves.
    fn key(item: &Value) -> Option<String> {
        let id = item["id"].as_str().filter(|id| !id.is_empty())?;
        let (kind, revision, action) = (&item["kind"], &item["revision"], &item["action"]);
        Some(format!("{kind} {revision} {action} {id}"))
    }
}

/// A message in the turns: a part, and the bytes of its text that are the
/// message. Texts that follow each other are one part, and the newest may not
/// be one yet.
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub turn: usize,
    pub part: usize,
    pub text: std::ops::Range<usize>,
}

/// One step of the agent's plan (Claude's `TodoWrite`, Codex's `update_plan`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanStep {
    pub content: String,
    pub status: PlanStatus,
    /// Present-tense phrasing for the step being worked on right now.
    pub active_form: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanStatus {
    Pending,
    InProgress,
    Completed,
}

impl PlanStatus {
    fn parse(s: &str) -> Self {
        match s {
            "in_progress" => Self::InProgress,
            "completed" => Self::Completed,
            _ => Self::Pending,
        }
    }
}

/// The agent's current plan — a last-write-wins snapshot, replaced whole
/// whenever the agent rewrites it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub steps: Vec<PlanStep>,
    pub updated_at: Option<String>,
}

impl Plan {
    pub fn done(&self) -> usize {
        self.steps
            .iter()
            .filter(|s| s.status == PlanStatus::Completed)
            .count()
    }

    /// The step in flight, if any — what the agent says it's doing right now.
    pub fn current(&self) -> Option<&PlanStep> {
        self.steps
            .iter()
            .find(|s| s.status == PlanStatus::InProgress)
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
}

fn plan_from_item(item: &Value) -> Plan {
    let steps = item
        .get("steps")
        .and_then(|s| s.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|st| {
                    let content = st.get("content").and_then(|c| c.as_str())?.trim();
                    if content.is_empty() {
                        return None;
                    }
                    Some(PlanStep {
                        content: content.to_string(),
                        status: PlanStatus::parse(
                            st.get("status").and_then(|s| s.as_str()).unwrap_or(""),
                        ),
                        active_form: st
                            .get("activeForm")
                            .and_then(|a| a.as_str())
                            .map(str::trim)
                            .filter(|a| !a.is_empty())
                            .map(str::to_string),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Plan {
        steps,
        updated_at: item
            .get("updatedAt")
            .and_then(|u| u.as_str())
            .map(str::to_string),
    }
}

/// A conversation folded *incrementally* — the state a delta feed needs.
///
/// The daemon's `/conversation/stream` sends `{session_id, seq, reset, items}`
/// as they happen, so the client can't re-derive the fold from scratch each
/// time: joining a tool result to its call, deduping replayed ids, and gluing
/// per-token text fragments all need what came before. This holds exactly that
/// and nothing more.
///
/// The open assistant text run stays *pending* rather than being committed on
/// every fragment: `pending_text` is what the renderer draws as the live tail,
/// and it lands in a real `Part::Text` when something else closes the run. That
/// is also what preserves the one-trim-at-the-end rule — a fragment is never
/// trimmed individually, because whitespace-only tokens are the glue between
/// words.
pub struct ConvFold {
    /// Stream sessions store per-token fragments (concatenated verbatim); PTY
    /// sessions store whole blocks (joined with a blank line).
    stream: bool,
    turns: Vec<Turn>,
    /// The open assistant text run, untrimmed and uncommitted.
    pending: String,
    /// The `message_id` of the newest text in `pending`.
    pending_id: Option<String>,
    /// Items that came while `pending` was open. They go right behind it: a
    /// message is not over between two pieces of it.
    held: Vec<ItemLine>,
    /// [`ItemLine::key`] of every one shown.
    seen_items: HashSet<String>,
    /// tool_use id → (turn index, part index), so a later result can attach.
    tool_loc: HashMap<String, (usize, usize)>,
    /// Every tool_use id seen — a second occurrence is always a replay.
    seen_tool_ids: HashSet<String>,
    /// Sequence of the last item applied (claudemon's per-session counter).
    seq: u64,
    /// Bumped whenever `turns` structurally changes (a turn or part appended, a
    /// tool result attached, a reset). The render memo keys off this so a
    /// streamed token — which only touches `pending` — no longer invalidates the
    /// wrapped render of the entire committed conversation. See
    /// `App::transcript_cache`.
    commits: u64,
    plan: Option<Plan>,
    /// The files that changed.
    files: crate::changes::Log,
    /// The last snapshot was a window that starts after the log's first
    /// retained item, so older history exists that this fold does not hold.
    older: bool,
    /// The log life the fold's `seq` counts in, when the daemon named one (a
    /// live log does; a replay of a stopped session's file does not).
    epoch: Option<u64>,
    /// First sequence of the window last adopted.
    window_first: Option<u64>,
    /// Where each message is, by its id.
    messages: HashMap<String, (usize, usize)>,
    /// The ids of the messages in `pending`.
    pending_messages: Vec<String>,
    reactions: Vec<Reaction>,
}

/// One reaction on a message, left by the `user` or the `agent`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Reaction {
    message_id: String,
    by: String,
    emoji: String,
}

impl ConvFold {
    pub fn new(stream: bool) -> Self {
        Self {
            stream,
            turns: Vec::new(),
            pending: String::new(),
            pending_id: None,
            held: Vec::new(),
            seen_items: HashSet::new(),
            tool_loc: HashMap::new(),
            seen_tool_ids: HashSet::new(),
            seq: 0,
            commits: 0,
            plan: None,
            files: crate::changes::Log::default(),
            older: false,
            epoch: None,
            window_first: None,
            messages: HashMap::new(),
            pending_messages: Vec::new(),
            reactions: Vec::new(),
        }
    }

    /// Take the session's reactions (`{version, items}`), all there are.
    pub fn set_reactions(&mut self, list: &Value) {
        let reactions = Vec::deserialize(&list["items"]).unwrap_or_default();
        if reactions != self.reactions {
            self.reactions = reactions;
            self.commits += 1;
        }
    }

    /// The reactions on the message in this part of a turn, or on the open
    /// assistant text, each with who left it.
    pub fn reactions_on(&self, part: Option<(usize, usize)>, agent: &str) -> String {
        let is_on = |id: &String| match part {
            Some(part) => self.messages.get(id) == Some(&part),
            None => self.pending_messages.contains(id),
        };
        let on = self.reactions.iter().filter(|left| is_on(&left.message_id));
        let who = |by: &str| if by == "user" { "you" } else { agent }.to_owned();
        let named = on.map(|left| format!("{} {}", left.emoji, who(&left.by)));
        named.collect::<Vec<_>>().join("  ")
    }

    /// Whether `snapshot` holds exactly what this fold already does: the same
    /// window of the same log life at the same sequence. Within one epoch every
    /// change advances `seq`, so equality means nothing was appended, and the
    /// snapshot can be dropped without re-folding (and re-rendering) it.
    /// Anything the daemon did not say, an epoch above all, reads as "no".
    pub fn stands_at(&self, snapshot: &Value) -> bool {
        let field = |key: &str| snapshot.get(key).and_then(|s| s.as_u64());
        self.epoch.is_some()
            && self.epoch == field("epoch")
            && field("seq") == Some(self.seq)
            && self.window_first.is_some()
            && self.window_first == field("window_first_seq")
    }

    /// Whether the fold ends at item `seq` of log life `epoch`.
    pub fn is_at(&self, seq: Option<u64>, epoch: u64) -> bool {
        self.epoch == Some(epoch) && seq == Some(self.seq)
    }

    /// Record the log life a delta frame counts in. A reset frame starts the
    /// fold over in that life; any other frame naming a different one means the
    /// fold's position can no longer be compared with a snapshot's.
    pub fn note_epoch(&mut self, reset: bool, epoch: Option<u64>) {
        if reset {
            self.epoch = epoch;
            // Which item it starts at only a snapshot says.
            self.window_first = None;
        } else if epoch.is_some() && epoch != self.epoch {
            self.epoch = None;
        }
    }

    /// The first and last item it holds; `None` when it does not know the first.
    pub fn window(&self) -> Option<(u64, u64)> {
        Some((self.window_first?, self.seq))
    }

    /// Whether the daemon retains history older than what this fold holds
    /// (the fold was seeded from the newest page of a longer log).
    pub fn has_older(&self) -> bool {
        self.older
    }

    pub fn turns(&self) -> &[Turn] {
        &self.turns
    }

    /// Monotonic counter of structural changes to `turns` — the cache key for
    /// anything that renders the committed conversation.
    pub fn commits(&self) -> u64 {
        self.commits
    }

    /// The live, uncommitted assistant text — trimmed for display only.
    pub fn pending_text(&self) -> Option<&str> {
        let t = self.pending.trim();
        (!t.is_empty()).then_some(t)
    }

    /// The items that wait for the end of [`Self::pending_text`], to be drawn
    /// behind it: nothing may ever come to close it.
    pub fn held_items(&self) -> &[ItemLine] {
        &self.held
    }

    /// The files that changed, with what the engine `answered` when it was
    /// asked for them.
    pub fn changes(&self, answered: Option<&crate::changes::Answer>) -> crate::changes::Changes {
        self.files.changes(answered)
    }

    /// The last item it holds.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn plan(&self) -> Option<&Plan> {
        self.plan.as_ref().filter(|p| !p.is_empty())
    }

    /// Adopt a full snapshot (`GET /sessions/:id/conversation`), discarding
    /// whatever was folded before. `seq` follows the snapshot's own count so a
    /// later delta can be sequenced against it.
    pub fn adopt_snapshot(&mut self, v: &Value) {
        let items = v.get("items").and_then(|i| i.as_array());
        let count = items.map(|a| a.len()).unwrap_or(0) as u64;
        self.clear();
        if let Some(items) = items {
            self.apply_items(items);
        }
        self.set_reactions(&v["reactions"]);
        // Take the snapshot's own `seq`. The item count is NOT it: the daemon
        // folds streamed assistant-text fragments into one retained item while
        // `seq` keeps counting every fragment, so on any stream session the two
        // diverge by hundreds within a turn. Deriving seq from the count left
        // `apply_delta`'s continuity check permanently unsatisfiable — every
        // delta read as a gap, every gap triggered a snapshot refetch, and the
        // refetch restored the same wrong seq. That is a refetch per token, not
        // merely a redundant one.
        //
        // `count` remains the fallback for a daemon too old to send `seq`.
        self.seq = v.get("seq").and_then(|s| s.as_u64()).unwrap_or(count);
        // A window that starts past the first retained item leaves older
        // history on the daemon. Either field missing (an old daemon, a whole
        // read) means there is nothing to page back to.
        let seq_of = |key: &str| v.get(key).and_then(|s| s.as_u64());
        self.epoch = seq_of("epoch");
        self.window_first = seq_of("window_first_seq");
        self.older = matches!(
            (seq_of("window_first_seq"), seq_of("first_seq")),
            (Some(window), Some(first)) if window > first
        );
    }

    /// Where the item `id` of `snapshot` is in the turns folded from it.
    pub fn place_in(&self, snapshot: &Value, id: u64) -> Option<Place> {
        let ids = snapshot["item_ids"].as_array()?;
        let at = ids.iter().position(|held| held.as_u64() == Some(id))?;
        let items = snapshot["items"].as_array()?.get(..=at)?;
        let mut until = Self::new(self.stream);
        until.apply_items(items);
        // A piece of a message has what came before it in the chat behind it.
        let behind = match ItemLine::of(&items[at]) {
            Some(_) => 0,
            None => until.held.len(),
        };
        until.flush_text();
        let turn = until.turns.len().checked_sub(1)?;
        let part = until.turns[turn].parts.len().checked_sub(1 + behind)?;
        let Part::Text(text) = &until.turns[turn].parts[part] else {
            return None;
        };
        let said = items[at]["text"].as_str().unwrap_or(text).trim();
        Some(Place {
            turn,
            part,
            text: text.len().saturating_sub(said.len())..text.len(),
        })
    }

    /// Apply one `conversation.delta` frame.
    ///
    /// Returns `false` when the frame can't be sequenced onto what we have —
    /// `seq` must equal `last_seq + items.len()`, per the daemon's contract —
    /// meaning a frame was missed and the caller must resync from the snapshot
    /// endpoint. A `reset` frame is always applicable: it means the log was
    /// rebuilt, so prior state is void by definition.
    pub fn apply_delta(&mut self, seq: u64, reset: bool, items: &[Value]) -> bool {
        if reset {
            self.clear();
            self.apply_items(items);
            self.seq = seq;
            // A read tells whether there is more before it: a chat picked up
            // again arrives as its end only (see `App::apply_conv_delta`).
            self.older = false;
            return true;
        }
        // Already seen (a reconnect replays the tail) — not a gap, just old.
        if seq <= self.seq {
            return true;
        }
        if seq != self.seq + items.len() as u64 {
            return false;
        }
        self.apply_items(items);
        self.seq = seq;
        true
    }

    fn clear(&mut self) {
        self.commits += 1;
        self.turns.clear();
        self.pending.clear();
        self.pending_id = None;
        self.held.clear();
        self.seen_items.clear();
        self.tool_loc.clear();
        self.seen_tool_ids.clear();
        self.messages.clear();
        self.pending_messages.clear();
        self.files = crate::changes::Log::default();
        self.seq = 0;
        // The plan deliberately survives a reset: it is last-write-wins session
        // state that happens to ride the conversation, not a transcript row, and
        // a rebuilt log replays it anyway.
    }

    /// Append a part to the open turn, starting a new turn on a role change.
    fn push(&mut self, role: Role, part: Part) -> (usize, usize) {
        self.push_from(role, None, part)
    }

    /// [`Self::push`], for a user turn another agent (`from`) wrote.
    fn push_from(&mut self, role: Role, from: Option<&str>, part: Part) -> (usize, usize) {
        if self.turns.last().map(|t| (t.role, t.from.as_deref())) != Some((role, from)) {
            self.turns.push(Turn {
                role,
                from: from.map(str::to_owned),
                parts: Vec::new(),
            });
        }
        let ti = self.turns.len() - 1;
        self.turns[ti].parts.push(part);
        self.commits += 1;
        (ti, self.turns[ti].parts.len() - 1)
    }

    /// Whether a call under `id`, which an earlier one has, is another one.
    fn names_another(&self, id: &str) -> bool {
        let Some(&(turn, part)) = self.tool_loc.get(id) else {
            return false;
        };
        let earlier = self.turns.get(turn).and_then(|turn| turn.parts.get(part));
        let has_ended = matches!(earlier, Some(Part::Tool { result, .. }) if result.is_some());
        let asked = self.turns.iter().rposition(|turn| turn.role == Role::User);
        has_ended && asked.is_some_and(|asked| turn < asked)
    }

    /// Commit the open text run as one part, trimmed exactly once, and what
    /// waited for its end behind it.
    fn flush_text(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.pending);
        let ids = std::mem::take(&mut self.pending_messages);
        let text = text.trim();
        if !text.is_empty() {
            let at = self.push(Role::Assistant, Part::Text(text.to_string()));
            self.messages.extend(ids.into_iter().map(|id| (id, at)));
        }
        for item in std::mem::take(&mut self.held) {
            self.push(Role::Assistant, Part::Item(item));
        }
    }

    fn apply_items(&mut self, items: &[Value]) {
        for item in items {
            match item.get("kind").and_then(|k| k.as_str()).unwrap_or("") {
                "user_message" => {
                    self.flush_text();
                    let text = item.get("text").and_then(|t| t.as_str()).unwrap_or("");
                    // What the hub put before the user's words is for the agent.
                    let text = workspacer_kernel::hub_blocks::user_words(text).trim();
                    if text.is_empty() || is_meta_noise(text) {
                        continue;
                    }
                    self.files.message(item);
                    let at = match workspacer_kernel::agent_message::agent_message(text) {
                        Some(message) => self.push_from(
                            Role::User,
                            Some(message.sender()),
                            Part::Text(message.text.trim().to_string()),
                        ),
                        None => self.push(Role::User, Part::Text(text.to_string())),
                    };
                    if let Some(id) = item["message_id"].as_str() {
                        self.messages.insert(id.to_owned(), at);
                    }
                }
                "assistant_text" => {
                    let text = item.get("text").and_then(|t| t.as_str()).unwrap_or("");
                    // An error is a part of its own.
                    let is_error = item.get("error").is_some_and(Value::is_object);
                    let id = item.get("message_id").and_then(Value::as_str);
                    // What is held belongs between two messages. Text without an id
                    // (a notice, questions, an error) never goes on another.
                    let is_next =
                        !self.held.is_empty() && (id.is_none() || id != self.pending_id.as_deref());
                    if is_error || is_next {
                        self.flush_text();
                    }
                    self.pending_id = id.map(str::to_owned);
                    let id = id.unwrap_or_default();
                    if !id.is_empty() && self.pending_messages.iter().all(|held| held != id) {
                        self.pending_messages.push(id.to_owned());
                    }
                    if self.stream {
                        // Never trim or drop a fragment — whitespace-only tokens
                        // are the joining glue between words.
                        self.pending.push_str(text);
                    } else {
                        let block = text.trim();
                        if !block.is_empty() {
                            if !self.pending.is_empty() {
                                self.pending.push_str("\n\n");
                            }
                            self.pending.push_str(block);
                        }
                    }
                    if is_error {
                        self.flush_text();
                    }
                }
                "tool_use" => {
                    // Dedup by id first, so a replayed call vanishes without even
                    // breaking the coalescing of the text around it. Some models
                    // name each turn's first call alike: one that follows a new
                    // message, with the earlier one settled, is another call.
                    let id = item
                        .get("id")
                        .and_then(|i| i.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    if let Some(id) = &id {
                        if !self.seen_tool_ids.insert(id.clone()) && !self.names_another(id) {
                            continue;
                        }
                    }
                    self.flush_text();
                    let name = item
                        .get("name")
                        .and_then(|n| n.as_str())
                        .unwrap_or("tool")
                        .to_string();
                    let summary = tool_summary(item.get("input"));
                    let edits = edit_pairs(item.get("input"));
                    self.files.call(id.as_deref(), &item["input"]);
                    let loc = self.push(
                        Role::Assistant,
                        Part::Tool {
                            name,
                            summary,
                            result: None,
                            edits,
                        },
                    );
                    if let Some(id) = id {
                        self.tool_loc.insert(id, loc);
                    }
                }
                "tool_result" => {
                    self.flush_text();
                    let tid = item
                        .get("tool_use_id")
                        .and_then(|t| t.as_str())
                        .unwrap_or("");
                    let content = item
                        .get("content")
                        .and_then(|c| c.as_str())
                        .unwrap_or("")
                        .trim();
                    let is_error = item
                        .get("is_error")
                        .and_then(|e| e.as_bool())
                        .unwrap_or(false);
                    self.files.result(tid, is_error, content);
                    if content.is_empty() {
                        // Still settles the call: a Code Mode script's own
                        // calls finish without output on the wire, and a
                        // card waiting for output would run forever.
                        if let Some(&(ti, pi)) = self.tool_loc.get(tid) {
                            if let Some(Part::Tool { result, .. }) =
                                self.turns.get_mut(ti).and_then(|t| t.parts.get_mut(pi))
                            {
                                if result.is_none() {
                                    *result = Some(if is_error {
                                        "error: failed".into()
                                    } else {
                                        String::new()
                                    });
                                    self.commits += 1;
                                }
                            }
                        }
                        continue;
                    }
                    if let Some(&(ti, pi)) = self.tool_loc.get(tid) {
                        if let Some(Part::Tool { result, .. }) =
                            self.turns.get_mut(ti).and_then(|t| t.parts.get_mut(pi))
                        {
                            let snippet = truncate(content, 200);
                            *result = Some(if is_error {
                                format!("error: {snippet}")
                            } else {
                                snippet
                            });
                            self.commits += 1;
                        }
                    }
                }
                "usage" => {
                    // Ignored entirely — claudemon interleaves a usage item before
                    // every PTY assistant row's text, so treating it as a boundary
                    // would defeat the blank-line block coalescing above.
                }
                "plan" => {
                    // Session state, not a transcript row: last-write-wins, and
                    // it must NOT close the open text run (the agent rewrites its
                    // plan mid-message all the time).
                    self.plan = Some(plan_from_item(item));
                }
                "slash_command" => {
                    // A slash-command run. On stream sessions it arrives twice
                    // (driver send echo + transcript tailer parse of the CLI's
                    // echo row) — the daemon doesn't dedup, so drop an identical
                    // repeat here, mirroring the desktop applier.
                    self.flush_text();
                    let name = item.get("name").and_then(|n| n.as_str()).unwrap_or("");
                    if name.is_empty() {
                        continue;
                    }
                    let args = item.get("args").and_then(|a| a.as_str()).unwrap_or("");
                    let line = if args.is_empty() {
                        format!("/{name}")
                    } else {
                        format!("/{name} {args}")
                    };
                    // An item may have come in between.
                    let says_more =
                        |t: &&Turn| !t.parts.iter().all(|part| matches!(part, Part::Item(_)));
                    let last = self.turns.iter().rev().find(says_more);
                    let dup = last.filter(|t| t.role == Role::User).is_some_and(|t| {
                        t.parts
                            .iter()
                            .any(|p| matches!(p, Part::Text(s) if *s == line))
                    });
                    if !dup {
                        self.files.message(item);
                        self.push(Role::User, Part::Text(line));
                    }
                }
                "command_output" => {
                    // The command's local output — render like a tool row so the
                    // snippet/expansion affordances come for free.
                    self.flush_text();
                    let output = item
                        .get("output")
                        .and_then(|o| o.as_str())
                        .unwrap_or("")
                        .trim();
                    if output.is_empty() {
                        continue;
                    }
                    let is_error = item
                        .get("is_error")
                        .and_then(|e| e.as_bool())
                        .unwrap_or(false);
                    let snippet = truncate(output, 200);
                    self.push(
                        Role::Assistant,
                        Part::Tool {
                            name: "command output".to_string(),
                            summary: String::new(),
                            result: Some(if is_error {
                                format!("error: {snippet}")
                            } else {
                                snippet
                            }),
                            edits: Vec::new(),
                        },
                    );
                }
                "reasoning" | "compaction" | "model_switch" | "decision" => {
                    // Not shown, and still a boundary between messages.
                    self.flush_text();
                }
                // Shown in the Changes pane, and not a line of the chat.
                "file" => self.files.file(item),
                // What an agent made or touched, and kinds of a later version:
                // one can come between two pieces of a message.
                _ => {
                    let Some(line) = ItemLine::of(item) else {
                        continue;
                    };
                    if ItemLine::key(item).is_some_and(|key| !self.seen_items.insert(key)) {
                        continue;
                    }
                    if self.pending.is_empty() {
                        self.push(Role::Assistant, Part::Item(line));
                    } else {
                        self.held.push(line);
                    }
                }
            }
        }
    }
}

/// The `(old_string, new_string)` pairs of an edit-tool input, if any:
/// a top-level `old_string`/`new_string` pair (Claude Edit), plus every entry
/// of an `edits` array (MultiEdit); or, for managed providers whose edits
/// arrive as a unified patch (Codex `apply_patch` carries `diff`), the
/// removed/added line groups of that patch. Empty for every other tool shape.
pub(crate) fn edit_pairs(input: Option<&Value>) -> Vec<(String, String)> {
    let Some(obj) = input.and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    let pair_of = |o: &serde_json::Map<String, Value>| -> Option<(String, String)> {
        // OpenCode writes them the other way.
        let text = |key, other| o.get(key).or_else(|| o.get(other))?.as_str();
        let old = text("old_string", "oldString")?;
        let new = text("new_string", "newString")?;
        (!old.is_empty() || !new.is_empty()).then(|| (old.to_string(), new.to_string()))
    };
    let mut out = Vec::new();
    if let Some(p) = pair_of(obj) {
        out.push(p);
    }
    if let Some(edits) = obj.get("edits").and_then(|e| e.as_array()) {
        out.extend(
            edits
                .iter()
                .filter_map(|e| e.as_object())
                .filter_map(pair_of),
        );
    }
    if out.is_empty() {
        if let Some(diff) = obj.get("diff").and_then(|v| v.as_str()) {
            out = unified_diff_pairs(diff);
        }
    }
    out
}

/// Fold a unified patch into `(removed, added)` line groups, one pair per
/// contiguous `-`/`+` run, so it renders through the same colored-diff path as
/// Claude's Edit pairs. Headers and context lines act as group separators and
/// are dropped.
fn unified_diff_pairs(diff: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let (mut old, mut new) = (String::new(), String::new());
    let flush = |old: &mut String, new: &mut String, out: &mut Vec<(String, String)>| {
        if !old.is_empty() || !new.is_empty() {
            out.push((std::mem::take(old), std::mem::take(new)));
        }
    };
    // The old and new lines still to come of the hunk it is in.
    let mut hunk: Option<(u64, u64)> = None;
    let mut lines = diff.lines().peekable();
    while let Some(line) = lines.next() {
        let is_hunk = line.starts_with("@@");
        // In a hunk they are lines that begin with `--` and `++`.
        let is_header = hunk.is_none()
            && line.starts_with("--- ")
            && lines.peek().is_some_and(|next| next.starts_with("+++ "));
        if is_hunk || is_header {
            flush(&mut old, &mut new, &mut out);
            if is_header {
                lines.next();
            } else {
                // One that does not say its size ends at the next header.
                hunk = Some(hunk_size(line).unwrap_or((u64::MAX, u64::MAX)));
            }
            continue;
        }
        let (of_old, of_new) = match line.as_bytes().first() {
            Some(b'-') => {
                // A `-` after `+` starts a new change group, keeping hunk order.
                if !new.is_empty() {
                    flush(&mut old, &mut new, &mut out);
                }
                old.push_str(&line[1..]);
                old.push('\n');
                (1, 0)
            }
            Some(b'+') => {
                new.push_str(&line[1..]);
                new.push('\n');
                (0, 1)
            }
            // `\ No newline at end of file`.
            Some(b'\\') => (0, 0),
            Some(b' ') | None => {
                flush(&mut old, &mut new, &mut out);
                (1, 1)
            }
            // No line of a hunk: the next file.
            Some(_) => {
                flush(&mut old, &mut new, &mut out);
                hunk = None;
                continue;
            }
        };
        hunk = hunk
            .map(|(old, new)| (old.saturating_sub(of_old), new.saturating_sub(of_new)))
            .filter(|left| *left != (0, 0));
    }
    flush(&mut old, &mut new, &mut out);
    out
}

/// The old and new lines of a hunk, by its `@@ -1,3 +1,4 @@`.
fn hunk_size(line: &str) -> Option<(u64, u64)> {
    let mut ranges = line.split_whitespace().skip(1);
    let mut size = |sign| {
        let range = ranges.next()?.strip_prefix(sign)?;
        range
            .split_once(',')
            .map_or(Some(1), |(_, size)| size.parse().ok())
    };
    Some((size('-')?, size('+')?))
}

/// Slash-command echoes, injected reminders, and background-task notifications
/// (emitted by workflows) aren't real conversation.
fn is_meta_noise(text: &str) -> bool {
    const TAGS: [&str; 5] = [
        "<local-command",
        "<command-name",
        "<command-message",
        "<system-reminder",
        "<task-notification",
    ];
    TAGS.iter().any(|t| text.starts_with(t))
}

/// A one-line gist of a tool call, drawn from whichever well-known field is
/// present.
fn tool_summary(input: Option<&Value>) -> String {
    let Some(obj) = input.and_then(|v| v.as_object()) else {
        return String::new();
    };
    const KEYS: [&str; 8] = [
        "file_path",
        "path",
        "command",
        "pattern",
        "query",
        "url",
        "prompt",
        "description",
    ];
    for k in KEYS {
        match obj.get(k) {
            Some(Value::String(s)) if !s.is_empty() => return truncate(s, 64),
            // Codex's `shell`/`exec_command` sends the command as an argv
            // array rather than a string.
            Some(Value::Array(parts)) => {
                let joined = parts
                    .iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                if !joined.is_empty() {
                    return truncate(&joined, 64);
                }
            }
            _ => {}
        }
    }
    String::new()
}

pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() > max {
        let cut: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}…")
    } else {
        s.to_string()
    }
}

/// Compact window length for a status readout: `5h`, `7d`, `90m`. `None` when
/// the provider did not report a length, so callers keep the slot's own name.
pub fn window_short(mins: Option<u64>) -> Option<String> {
    let m = mins.filter(|m| *m > 0)?;
    Some(if m % 1440 == 0 {
        format!("{}d", m / 1440)
    } else if m % 60 == 0 {
        format!("{}h", m / 60)
    } else {
        format!("{m}m")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// All turns of a `/conversation` answer, the open one too.
    fn turns_from_conversation(v: &Value, transport: &Transport) -> Vec<Turn> {
        let mut fold = ConvFold::new(transport.is_stream());
        fold.adopt_snapshot(v);
        fold.flush_text();
        fold.turns
    }

    #[test]
    fn edit_pairs_reads_codex_unified_patch() {
        // Codex `apply_patch` ToolUse input: no old_string/new_string, the
        // change arrives as a unified `diff` (concatenated per-file patches).
        let input = serde_json::json!({
            "path": "src/a.rs",
            "diff": "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,3 +1,3 @@\n context\n-let x = 1;\n+let x = 2;\n context\n@@ -9,2 +9,3 @@\n+let added = true;\n",
            "changes": [{ "path": "src/a.rs", "kind": "update" }]
        });
        let pairs = edit_pairs(Some(&input));
        assert_eq!(
            pairs,
            vec![
                ("let x = 1;\n".to_string(), "let x = 2;\n".to_string()),
                (String::new(), "let added = true;\n".to_string()),
            ]
        );
    }

    #[test]
    fn edit_pairs_prefers_claude_shape_over_diff() {
        let input = serde_json::json!({
            "old_string": "a",
            "new_string": "b",
            "diff": "-x\n+y\n"
        });
        assert_eq!(
            edit_pairs(Some(&input)),
            vec![("a".to_string(), "b".to_string())]
        );
    }

    #[test]
    fn tool_summary_joins_argv_arrays() {
        // Codex `shell` sends the command as argv, not a string.
        let input = serde_json::json!({ "command": ["bash", "-c", "ls -la"] });
        assert_eq!(tool_summary(Some(&input)), "bash -c ls -la");
    }

    #[test]
    fn a_reaction_is_on_the_message_it_names() {
        let mut f = ConvFold::new(true);
        f.adopt_snapshot(&serde_json::json!({
            "seq": 3,
            "items": [
                { "kind": "user_message", "text": "hi", "message_id": "u1" },
                { "kind": "assistant_text", "text": "hel", "message_id": "m1" },
                { "kind": "assistant_text", "text": "lo", "message_id": "m1" },
            ],
            "reactions": { "version": "1", "items": [
                { "message_id": "u1", "by": "agent", "emoji": "👍" },
                { "message_id": "gone", "by": "user", "emoji": "👎" },
            ]},
        }));
        assert_eq!(f.reactions_on(Some((0, 0)), "codex"), "👍 codex");
        assert_eq!(f.reactions_on(None, "codex"), "");
        // On the answer that is still the end of the chat, then under it.
        let commits = f.commits();
        let list =
            serde_json::json!({ "items": [{ "message_id": "m1", "by": "user", "emoji": "🎉" }] });
        f.set_reactions(&list);
        assert!(f.commits() > commits, "what is drawn is drawn again");
        assert_eq!(f.reactions_on(Some((0, 0)), "codex"), "");
        assert_eq!(f.reactions_on(None, "codex"), "🎉 you");
        f.apply_delta(
            4,
            false,
            &[serde_json::json!({ "kind": "user_message", "text": "more" })],
        );
        assert_eq!(f.reactions_on(Some((1, 0)), "codex"), "🎉 you");
    }

    fn frag(text: &str) -> Value {
        serde_json::json!({ "kind": "assistant_text", "text": text })
    }

    fn item_cases() -> Value {
        let cases = include_str!("../../../contracts/schemas/chat-item-cases.json");
        serde_json::from_str(cases).unwrap()
    }

    /// The `item` of each case of a linked kind (board to agent).
    fn linked_cases() -> Vec<Value> {
        let cases = item_cases();
        let items = cases["cases"].as_array().unwrap().iter();
        let items = items.map(|case| case["item"].clone());
        items.filter(|item| item["link"].is_object()).collect()
    }

    fn with(mut item: Value, key: &str, value: Value) -> Value {
        item[key] = value;
        item
    }

    /// Each item in a frame of its own, as a stream brings them.
    fn fold_of(stream: bool, items: &[Value]) -> ConvFold {
        let mut fold = ConvFold::new(stream);
        for (nth, item) in items.iter().enumerate() {
            assert!(fold.apply_delta(nth as u64 + 1, false, std::slice::from_ref(item)));
        }
        fold
    }

    /// The parts in order, and what is not committed yet: `you: Go`,
    /// `text`, `<board v2>`.
    fn told(fold: &ConvFold) -> Vec<String> {
        let parts = fold.turns().iter().flat_map(|turn| {
            turn.parts.iter().map(|part| match part {
                Part::Text(text) if turn.role == Role::User => format!("you: {text}"),
                Part::Text(text) => text.clone(),
                Part::Item(item) => format!("<{}>", item.what),
                Part::Tool { name, .. } => format!("[{name}]"),
            })
        });
        let held = fold.held_items().iter();
        parts
            .chain(fold.pending_text().map(str::to_owned))
            .chain(held.map(|item| format!("<{}>", item.what)))
            .collect()
    }

    /// What an agent made or touched, and kinds of a later version, come
    /// anywhere: `contracts/schemas/chat-item-cases.json`. What was said stays
    /// the same, and where there is a line for it, there is one.
    #[test]
    fn nothing_beside_what_is_said_changes_it() {
        let cases = item_cases();
        let all = |key: &str| cases[key].as_array().unwrap().clone();
        let mut beside = linked_cases();
        let mentioned = beside.iter().filter(|item| item["action"].is_string());
        let mentioned: Vec<_> = mentioned
            .map(|item| with(item.clone(), "action", "mentioned".into()))
            .collect();
        beside.extend(mentioned);
        beside.extend(all("unknown"));
        assert!(beside.len() > 5);
        let is_line = |part: &String| part.starts_with('<');
        for stream in all("streams") {
            let items = stream["items"].as_array().unwrap();
            let is_beside = |item: &&Value| item["kind"] == "*";
            let plain: Vec<_> = items.iter().filter(|i| !is_beside(i)).cloned().collect();
            for streams in [true, false] {
                let plain = told(&fold_of(streams, &plain));
                for beside in &beside {
                    let about = format!("{} {beside}", stream["name"]);
                    let with = items.iter().map(|i| if is_beside(&i) { beside } else { i });
                    let with = fold_of(streams, &with.cloned().collect::<Vec<_>>());
                    let live = told(&with);
                    let (lines, said): (Vec<_>, Vec<_>) = live.iter().cloned().partition(is_line);
                    // Two messages are joined unless an item is between them.
                    assert_eq!(
                        said.concat().replace("\n\n", ""),
                        plain.concat().replace("\n\n", ""),
                        "{about}"
                    );
                    let placed = items.iter().filter(is_beside).count();
                    let drawn = ItemLine::of(beside).is_some();
                    assert_eq!(lines.len(), placed * usize::from(drawn), "{about}");
                    // All of it reads the same once the message is over.
                    let mut over = with;
                    over.flush_text();
                    assert_eq!(told(&over), live, "{about}");
                }
                if streams {
                    let said = stream["says"].as_array().unwrap().iter();
                    let said = said.map(|said| {
                        let text = said["text"].as_str().unwrap().trim();
                        match said["by"].as_str() {
                            Some("user") => format!("you: {text}"),
                            _ => text.to_owned(),
                        }
                    });
                    // This app joins messages that follow each other.
                    if stream["name"] != "between two messages" {
                        assert_eq!(plain, said.collect::<Vec<_>>());
                    }
                }
            }
        }
        for item in all("cases")
            .iter()
            .map(|case| &case["item"])
            .chain(&all("unknownFields"))
        {
            fold_of(true, std::slice::from_ref(item));
        }
    }

    #[test]
    fn every_linked_kind_has_its_line_or_none() {
        let lines = linked_cases().into_iter().map(|item| {
            let line = ItemLine::of(&item)?;
            Some((line.what, line.title, line.url))
        });
        let line = |what: &str, title: &str, url: Option<&str>| {
            Some((what.to_owned(), title.to_owned(), url.map(str::to_owned)))
        };
        let pull = Some("https://github.com/o/r/pull/12");
        let ticket = Some("https://acme.atlassian.net/browse/PROJ-7");
        assert_eq!(
            lines.collect::<Vec<_>>(),
            [
                line("board v2", "Load test", None),
                line("board v2", "Load test", None),
                line("pull request created · o/r#12", "Faster start", pull),
                line("pull request created · o/r#12", "", pull),
                line("ticket attached · PROJ-7", "Slow start", ticket),
                line("ticket attached · PROJ-7", "", ticket),
                // The chat says nothing of files.
                None,
                None,
                line("codex agent", "Review", None),
                line("codex agent", "Review", None),
            ]
        );
    }

    #[test]
    fn a_mention_or_an_action_of_a_later_version_has_no_line() {
        for item in linked_cases() {
            if !item["action"].is_string() {
                continue;
            }
            for action in ["mentioned".into(), "sniffed".into(), Value::Null, 7.into()] {
                let item = with(item.clone(), "action", action);
                assert_eq!(ItemLine::of(&item), None, "{item}");
            }
        }
    }

    #[test]
    fn an_item_goes_behind_the_message_it_came_in() {
        let said = |text: &str, id: &str| with(frag(text), "message_id", id.into());
        let board = linked_cases()[0].clone();
        let agent = linked_cases().pop().unwrap();
        let go = serde_json::json!({ "kind": "user_message", "text": "Go" });
        let tool = serde_json::json!({ "kind": "tool_use", "id": "t1", "name": "Bash" });

        let mut items = vec![
            go,
            said("Hel", "m1"),
            board.clone(),
            agent,
            said("lo", "m1"),
        ];
        let mut fold = fold_of(true, &items);
        let whole = ["you: Go", "Hello", "<board v2>", "<codex agent>"];
        assert_eq!(told(&fold), whole);
        assert_eq!(
            fold.pending_text(),
            Some("Hello"),
            "and the message is open"
        );
        assert_eq!(fold.turns().len(), 1, "nothing goes on the user's turn");

        // Whatever is next, they are in front of it.
        for (next, reads) in [(said("Two", "m2"), "Two"), (tool, "[Bash]")] {
            items.truncate(5);
            items.push(next);
            let read = told(&fold_of(true, &items));
            assert_eq!(read[..4], whole);
            assert_eq!(read[4..], [reads]);
        }

        // A reset begins anew, with what waited as well.
        let commits = fold.commits();
        assert!(fold.apply_delta(2, true, &[said("Hi", "m1"), board.clone()]));
        assert_eq!(told(&fold), ["Hi", "<board v2>"]);
        assert!(fold.commits() > commits);
    }

    /// Notices, questions and errors of an older form have no message id, and
    /// two of them are not one message.
    #[test]
    fn an_item_stays_between_two_texts_without_an_id() {
        let board = item_cases()["cases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|case| case["item"].clone())
            .find(|item| item["kind"] == "board")
            .unwrap();
        let notice = |text: &str| serde_json::json!({"kind": "assistant_text", "text": text, "notice": true});
        for stream in [true, false] {
            let fold = fold_of(stream, &[notice("One"), board.clone(), notice("Two")]);
            let parts: Vec<_> = fold.turns.iter().flat_map(|turn| &turn.parts).collect();
            assert!(
                matches!(&parts[..], [Part::Text(one), Part::Item(_)] if one == "One"),
                "{parts:?}"
            );
            assert_eq!(fold.pending_text(), Some("Two"));
        }
        let command = serde_json::json!({"kind": "slash_command", "name": "compact"});
        let fold = fold_of(true, &[command.clone(), board, command]);
        let said = fold.turns.iter().filter(|turn| turn.role == Role::User);
        assert_eq!(said.count(), 1, "a command told twice");
    }

    #[test]
    fn an_item_with_nothing_said_goes_in_at_once() {
        let go = serde_json::json!({ "kind": "user_message", "text": "Go" });
        let mut fold = fold_of(true, &[go]);
        let commits = fold.commits();
        assert!(fold.apply_delta(2, false, &linked_cases()[..1]));
        assert!(fold.commits() > commits, "the lines are drawn again");
        let roles: Vec<Role> = fold.turns().iter().map(|turn| turn.role).collect();
        assert_eq!(roles, [Role::User, Role::Assistant]);
    }

    #[test]
    fn an_item_told_again_is_one_line() {
        let (board, pull) = (linked_cases()[0].clone(), linked_cases()[2].clone());
        let attached = with(pull.clone(), "action", "attached".into());
        let items = [
            board.clone(),
            board.clone(),
            with(board.clone(), "revision", 3.into()),
            attached,
            pull.clone(),
            pull,
            frag("Hm"),
            board,
        ];
        assert_eq!(
            told(&fold_of(true, &items)),
            [
                "<board v2>",
                "<board v3>",
                "<pull request attached · o/r#12>",
                "<pull request created · o/r#12>",
                "Hm"
            ]
        );
    }

    /// Titles are written by agents and by other sites.
    #[test]
    fn nothing_in_an_item_reaches_the_terminal_as_more_than_text() {
        let evil = "a\u{1b}]8;;http://x\u{7}b\r\nc\u{9b}2J\u{202e}d\u{2028}e";
        for item in linked_cases() {
            let mut item = item;
            for key in ["title", "label", "provider", "repo", "key"] {
                item[key] = evil.into();
            }
            item["link"]["open"] = "url".into();
            for target in [
                "https://x.dev/\u{1b}[2J",
                "https://x.dev/a b",
                "javascript:alert(1)",
                "file:///etc/passwd",
            ] {
                item["link"]["target"] = target.into();
                let Some(line) = ItemLine::of(&item) else {
                    continue;
                };
                let all = format!("{}{}", line.what, line.title);
                assert!(!all.contains(|c: char| c.is_control()), "{all:?}");
                assert!(!all.contains(['\u{202e}', '\u{2028}']), "{all:?}");
                assert_eq!(line.url, None, "{target:?}");
            }
        }
    }

    #[test]
    fn a_malformed_item_is_passed_over() {
        let odd = [Value::Null, 7.into(), "x".into(), serde_json::json!([{}])];
        for item in linked_cases() {
            let fields: Vec<String> = item.as_object().unwrap().keys().cloned().collect();
            for key in fields {
                for odd in &odd {
                    let of_one = |text: &str| with(frag(text), "message_id", "m1".into());
                    let odd = with(item.clone(), &key, odd.clone());
                    let items = [of_one("a"), odd, of_one("b")];
                    assert_eq!(told(&fold_of(true, &items))[0], "ab");
                }
            }
            let bare = serde_json::json!({ "kind": item["kind"] });
            fold_of(true, &[bare, Value::Null, "x".into()]);
        }
    }

    #[test]
    fn a_message_is_found_with_items_in_and_behind_it() {
        let said = |text: &str, id: &str| with(frag(text), "message_id", id.into());
        let (board, file) = (linked_cases()[0].clone(), linked_cases()[6].clone());
        let snapshot = serde_json::json!({
            "item_ids": [4, 5, 6, 7, 8],
            "items": [said("Hel", "m1"), board, file, said("lo", "m1"), said("Two", "m2")],
        });
        let mut fold = ConvFold::new(true);
        fold.adopt_snapshot(&snapshot);
        assert_eq!(told(&fold), ["Hello", "<board v2>", "Two"]);
        let place = |id| fold.place_in(&snapshot, id);
        let at = |part, text| {
            Some(Place {
                turn: 0,
                part,
                text,
            })
        };
        assert_eq!(place(4), at(0, 0..3));
        assert_eq!(place(7), at(0, 3..5));
        assert_eq!(place(8), at(2, 0..3));
        assert_eq!(place(5), None, "a line is no text");
    }

    /// The point of the fold being stateful: a token arrives, the open message
    /// grows, and nothing is re-derived. Fragments are glued verbatim — a
    /// whitespace-only token is the space between two words — and the whole run
    /// is trimmed exactly once, when something closes it.
    #[test]
    fn streamed_fragments_grow_the_open_message_without_committing_it() {
        let mut f = ConvFold::new(true);
        assert!(f.apply_delta(1, false, &[frag("Hel")]));
        assert_eq!(f.pending_text(), Some("Hel"));
        assert!(f.turns().is_empty(), "nothing committed mid-message");

        assert!(f.apply_delta(3, false, &[frag("lo,"), frag(" wor")]));
        assert!(f.apply_delta(4, false, &[frag("ld")]));
        assert_eq!(f.pending_text(), Some("Hello, world"));
        assert!(f.turns().is_empty());

        // A user message closes the run, committing it as one turn.
        assert!(f.apply_delta(
            5,
            false,
            &[serde_json::json!({ "kind": "user_message", "text": "next" })]
        ));
        assert_eq!(f.pending_text(), None);
        assert_eq!(f.turns().len(), 2);
        assert_eq!(
            f.turns()[0].parts,
            vec![Part::Text("Hello, world".into())],
            "glued verbatim, trimmed once"
        );
    }

    /// claudemon's contract: `seq` is the sequence of the LAST item in the
    /// frame, so a frame is applicable only when it continues from what we have.
    /// A hole means a frame was dropped and the client must resync — rendering a
    /// transcript with a gap in it would be worse than refetching.
    #[test]
    fn a_gap_in_the_sequence_is_reported_rather_than_papered_over() {
        let mut f = ConvFold::new(true);
        assert!(f.apply_delta(2, false, &[frag("a"), frag("b")]));

        // seq 5 after 2 means items 3 and 4 never arrived.
        assert!(
            !f.apply_delta(5, false, &[frag("e")]),
            "a gap must be reported"
        );
        // …and the fold is left untouched, so the resync has a clean base.
        assert_eq!(f.pending_text(), Some("ab"));

        // The very next contiguous frame still applies.
        assert!(f.apply_delta(3, false, &[frag("c")]));
        assert_eq!(f.pending_text(), Some("abc"));
    }

    /// A reconnect replays the tail, so already-seen frames must be idempotent
    /// rather than counted as gaps or duplicated into the transcript.
    #[test]
    fn a_replayed_frame_is_dropped_not_duplicated() {
        let mut f = ConvFold::new(true);
        assert!(f.apply_delta(1, false, &[frag("x")]));
        assert!(f.apply_delta(1, false, &[frag("x")]), "not a gap");
        assert_eq!(f.pending_text(), Some("x"), "and not applied twice");
    }

    /// `reset` means the log was rebuilt (transcript replaced or truncated), so
    /// prior state is void by definition and the frame always applies.
    #[test]
    fn a_reset_frame_replaces_everything_and_always_applies() {
        let mut f = ConvFold::new(true);
        f.apply_delta(2, false, &[frag("stale"), frag(" text")]);
        assert!(f.apply_delta(1, true, &[frag("fresh")]));
        assert_eq!(f.pending_text(), Some("fresh"));
        assert!(f.turns().is_empty());
    }

    /// A Code Mode script's own calls finish with an empty result: they still
    /// settle (a sub-agent card keyed on one must not run forever), render no
    /// output line, and an empty result never overwrites a real one.
    #[test]
    fn an_empty_tool_result_settles_the_call() {
        let mut f = ConvFold::new(true);
        f.apply_delta(
            3,
            false,
            &[
                serde_json::json!({ "kind": "tool_use", "id": "repl_1", "name": "Edit",
                    "input": { "file_path": "/w/a.rs", "old_string": "x", "new_string": "y" } }),
                serde_json::json!({ "kind": "tool_use", "id": "repl_2", "name": "Bash",
                    "input": { "command": "false" } }),
                serde_json::json!({ "kind": "tool_use", "id": "t3", "name": "Read",
                    "input": { "file_path": "/w/b.rs" } }),
            ],
        );
        let settled = |f: &ConvFold| {
            let parts = f.turns().iter().flat_map(|turn| &turn.parts);
            let result = |part: &Part| {
                matches!(
                    part,
                    Part::Tool {
                        result: Some(_),
                        ..
                    }
                )
            };
            parts.filter(|part| result(part)).count()
        };
        assert_eq!(settled(&f), 0);
        f.apply_delta(
            7,
            false,
            &[
                serde_json::json!({ "kind": "tool_result", "tool_use_id": "repl_1", "content": "" }),
                serde_json::json!({ "kind": "tool_result", "tool_use_id": "repl_2", "content": "",
                    "is_error": true }),
                serde_json::json!({ "kind": "tool_result", "tool_use_id": "t3", "content": "body" }),
                serde_json::json!({ "kind": "tool_result", "tool_use_id": "t3", "content": "" }),
            ],
        );
        let results: Vec<Option<String>> = f
            .turns()
            .iter()
            .flat_map(|t| &t.parts)
            .filter_map(|p| match p {
                Part::Tool { result, .. } => Some(result.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            results,
            vec![
                Some(String::new()),
                Some("error: failed".into()),
                Some("body".into())
            ]
        );
        assert_eq!(settled(&f), 3);
    }

    /// A tool result can land in a later frame than its call, which is exactly
    /// what the retained id→location map is for.
    #[test]
    fn a_tool_result_attaches_to_a_call_from_an_earlier_frame() {
        let mut f = ConvFold::new(true);
        f.apply_delta(
            1,
            false,
            &[serde_json::json!({
                "kind": "tool_use", "id": "t1", "name": "Bash",
                "input": { "command": "ls" }
            })],
        );
        f.apply_delta(2, false, &[frag("thinking…")]);
        f.apply_delta(
            3,
            false,
            &[serde_json::json!({
                "kind": "tool_result", "tool_use_id": "t1", "content": "a.txt"
            })],
        );

        let tool = f
            .turns()
            .iter()
            .flat_map(|t| &t.parts)
            .find_map(|p| match p {
                Part::Tool { name, result, .. } if name == "Bash" => Some(result.clone()),
                _ => None,
            })
            .expect("the Bash call is in the transcript");
        assert_eq!(tool.as_deref(), Some("a.txt"));
    }

    /// The plan is session state that happens to ride the conversation: it must
    /// replace wholesale, and it must NOT close the open assistant message (the
    /// agent rewrites its plan mid-sentence all the time).
    #[test]
    fn a_plan_item_updates_the_plan_without_breaking_the_open_message() {
        let mut f = ConvFold::new(true);
        f.apply_delta(1, false, &[frag("working")]);
        f.apply_delta(
            2,
            false,
            &[serde_json::json!({
                "kind": "plan",
                "updatedAt": "2026-07-25T00:00:00Z",
                "steps": [
                    { "content": "one", "status": "completed" },
                    { "content": "two", "status": "in_progress", "activeForm": "doing two" },
                    { "content": "three", "status": "pending" }
                ]
            })],
        );
        f.apply_delta(3, false, &[frag(" on it")]);

        assert_eq!(f.pending_text(), Some("working on it"), "message intact");
        let plan = f.plan().expect("plan published");
        assert_eq!(plan.steps.len(), 3);
        assert_eq!(plan.done(), 1);
        assert_eq!(plan.current().map(|s| s.content.as_str()), Some("two"));
        assert_eq!(
            plan.current().and_then(|s| s.active_form.as_deref()),
            Some("doing two")
        );

        // Last-write-wins: a rewrite replaces the whole plan.
        f.apply_delta(
            4,
            false,
            &[serde_json::json!({
                "kind": "plan",
                "steps": [{ "content": "only", "status": "completed" }]
            })],
        );
        assert_eq!(f.plan().unwrap().steps.len(), 1);
        assert_eq!(f.plan().unwrap().done(), 1);
    }

    /// An empty plan reads as "no plan" rather than an empty panel.
    #[test]
    fn an_empty_plan_is_treated_as_absent() {
        let mut f = ConvFold::new(true);
        f.apply_delta(
            1,
            false,
            &[serde_json::json!({ "kind": "plan", "steps": [] })],
        );
        assert!(f.plan().is_none());
    }

    #[test]
    fn unified_diff_pairs_starts_new_group_when_minus_follows_plus() {
        // An add-then-remove hunk must stay two ordered pairs — the `-` line
        // after a `+` run starts a new group instead of merging into one
        // ("removed", "added") pair, which would invert the diff's hunk order.
        let input = serde_json::json!({ "diff": "+added\n-removed\n" });
        assert_eq!(
            edit_pairs(Some(&input)),
            vec![
                (String::new(), "added\n".to_string()),
                ("removed\n".to_string(), String::new()),
            ]
        );
    }

    /// A line that begins with `--` or `++` looks like a header, and is one
    /// only between two hunks.
    #[test]
    fn a_line_in_a_hunk_is_no_header() {
        let pair = |old: &str, new: &str| (old.to_owned(), new.to_owned());
        let counted = "--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@\n ctx\n--- old comment\n+++ i;\n\
                       --- a/y\n+++ b/y\n@@ -1 +1 @@ fn\n--- a\n\\ No newline at end of file\n+b\n";
        let all = vec![pair("-- old comment\n", "++ i;\n"), pair("-- a\n", "b\n")];
        assert_eq!(unified_diff_pairs(counted), all);
        // A patch of Codex's has no sizes, and a `diff` may have no hunks.
        let patch = "*** Begin Patch\n*** Update File: x\n@@\n--- old comment\n+++ i;\n\
                     *** Update File: y\n@@ fn\n--- a\n+b\n*** End Patch";
        assert_eq!(unified_diff_pairs(patch), all);
        assert_eq!(unified_diff_pairs("+++i;\n"), [pair("", "++i;\n")]);
        let plain = "--- a/x\n+++ b/x\n-one\n+two\n";
        assert_eq!(unified_diff_pairs(plain), [pair("one\n", "two\n")]);
        // Two files, the first without sizes.
        let two = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@\n-1\n\
                   diff --git a/y b/y\n--- a/y\n+++ b/y\n@@\n-2\n";
        assert_eq!(unified_diff_pairs(two), [pair("1\n", ""), pair("2\n", "")]);
    }

    #[test]
    fn unified_diff_pairs_keeps_deletion_only_groups() {
        // Pure deletions produce pairs with an empty new-side and must not be
        // dropped; a patch ending in `-` lines relies on the trailing flush.
        assert_eq!(
            unified_diff_pairs("@@\n-gone1\n ctx\n-gone2\n"),
            vec![
                ("gone1\n".to_string(), String::new()),
                ("gone2\n".to_string(), String::new()),
            ]
        );
    }

    #[test]
    fn tool_summary_falls_through_when_argv_join_is_empty() {
        // An empty argv array yields an empty join — the scan must continue to
        // a later usable key rather than returning the blank summary.
        let input = serde_json::json!({ "command": [], "description": "list files" });
        assert_eq!(tool_summary(Some(&input)), "list files");

        // Same for an argv of non-strings (`query` comes after `command` in
        // the KEYS scan, so this only passes if the empty join falls through).
        let input = serde_json::json!({ "command": [1, 2], "query": "/a" });
        assert_eq!(tool_summary(Some(&input)), "/a");
    }

    #[test]
    fn parses_live_sessions_list_shape() {
        // Exactly what claudemon's GET /sessions returns (with the new usage block).
        let json = serde_json::json!([{
            "session_id": "abc",
            "cwd": "/home/u/proj",
            "mode": "responding",
            "pending": null,
            "started_at": "2026-06-04T03:00:00Z",
            "updated_at": "2026-06-04T03:00:10Z",
            "tool_calls": 3,
            "last_event": "PreToolUse",
            "usage": {
                "model": "claude-sonnet-4-6",
                "context_tokens": 5200,
                "context_limit": 200000,
                "cost_usd": 0.042
            }
        }]);
        let agents: Vec<Agent> = serde_json::from_value(json).unwrap();
        assert_eq!(agents.len(), 1);
        let a = &agents[0];
        assert_eq!(a.session_id, "abc");
        assert_eq!(a.state(), "responding");
        assert!(a.is_busy() && !a.is_waiting());
        assert_eq!(a.short_cwd(), "…/u/proj");
        assert!(a.approval().is_none() && a.questions().is_none());
        // usage comes straight from the API now — no transcript fetch needed.
        let u = a.usage.as_ref().expect("usage present");
        assert_eq!(u.model.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(u.context_tokens, 5200);
        assert_eq!(u.context_limit, Some(200_000));
        assert!((u.cost_usd - 0.042).abs() < 1e-9);
    }

    #[test]
    fn parses_sessions_list_without_usage() {
        // Daemons that don't yet emit the usage block must still deserialize.
        let json = serde_json::json!([{
            "session_id": "abc",
            "mode": "responding",
        }]);
        let agents: Vec<Agent> = serde_json::from_value(json).unwrap();
        assert!(agents[0].usage.is_none());
    }

    #[test]
    fn provider_wire_field_parses_and_defaults_to_claude() {
        // Explicit provider is carried through verbatim.
        let a: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "x", "mode": "input", "provider": "codex"
        }))
        .unwrap();
        assert_eq!(a.provider, "codex");

        // Absent provider (older daemon / un-managed PTY) defaults to "claude".
        let a: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "y", "mode": "input"
        }))
        .unwrap();
        assert_eq!(a.provider, "claude");
    }

    #[test]
    fn derive_stats_prefers_statusline_then_falls_back_to_usage() {
        let agent: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "s",
            "mode": "responding",
            "usage": { "model": "claude-sonnet-4-6", "context_tokens": 50_000,
                       "context_limit": 200_000, "cost_usd": 1.0 }
        }))
        .unwrap();

        // No statusLine → transcript usage fallback (25% ctx, $1.00).
        let d = derive_stats(&agent, None);
        assert_eq!(d.model.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(d.context_pct, Some(25.0));
        assert_eq!(d.cost, Some(1.0));

        // statusLine present → its authoritative values win.
        let sl = StatusLine {
            model_display: Some("Opus 4.8".into()),
            context_used_pct: Some(73.0),
            context_window_size: Some(200_000),
            cost_usd: Some(12.5),
            ..Default::default()
        };
        let d = derive_stats(&agent, Some(&sl));
        assert_eq!(d.model.as_deref(), Some("Opus 4.8"));
        assert_eq!(d.context_pct, Some(73.0));
        assert_eq!(d.cost, Some(12.5));
    }

    #[test]
    fn derive_stats_rejects_a_disproved_200k_status_pair() {
        // This is the live Phase-2 specimen: the owner has resolved 1M from a
        // legacy `opus[1m]` request (or the equivalent canonical pair), while
        // Claude's raw status line still says 200K/100%. The same usage shape
        // also covers a native-1M Fable/Mythos model: clients consume the
        // owner's resolved window and never reverse-engineer its provenance.
        let agent: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "s",
            "mode": "responding",
            "usage": { "model": "claude-opus-5", "context_tokens": 356_380,
                       "context_limit": 1_000_000, "cost_usd": 1.0 }
        }))
        .unwrap();
        let sl: StatusLine = serde_json::from_value(serde_json::json!({
            "context_used_pct": 100.0,
            "context_window_size": 200_000
        }))
        .unwrap();

        assert_eq!(sl.context_window_size, Some(200_000));
        let pct = derive_stats(&agent, Some(&sl)).context_pct.unwrap();
        assert!((pct - 35.638).abs() < 1e-9, "pct={pct}");
    }

    #[test]
    fn derive_stats_preserves_a_truthful_200k_status_pair() {
        let agent: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "s",
            "mode": "responding",
            "usage": { "model": "claude-sonnet-5", "context_tokens": 90_000,
                       "context_limit": 200_000, "cost_usd": 1.0 }
        }))
        .unwrap();
        let sl = StatusLine {
            context_used_pct: Some(45.0),
            context_window_size: Some(200_000),
            ..Default::default()
        };

        assert_eq!(derive_stats(&agent, Some(&sl)).context_pct, Some(45.0));
    }

    #[test]
    fn derive_stats_names_legacy_context_as_waiting_instead_of_using_cumulative_usage() {
        let agent: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "s",
            "mode": "responding",
            "usage": { "context_tokens": 180_000, "context_limit": 200_000,
                       "total_input_tokens": 180_000, "total_output_tokens": 200 }
        }))
        .unwrap();
        let sl: StatusLine = serde_json::from_value(serde_json::json!({
            "context_window_size": 200_000,
            "context_usage_state": "waiting_for_runtime_usage"
        }))
        .unwrap();
        let stats = derive_stats(&agent, Some(&sl));
        assert!(stats.context_waiting);
        assert_eq!(stats.context_pct, None);
    }

    #[test]
    fn derive_stats_does_not_promote_an_unknown_window() {
        let agent: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "s",
            "mode": "responding",
            "usage": { "model": "unknown-model", "context_tokens": 356_380,
                       "cost_usd": 1.0 }
        }))
        .unwrap();
        let sl = StatusLine {
            context_used_pct: Some(100.0),
            context_window_size: Some(200_000),
            ..Default::default()
        };

        assert_eq!(derive_stats(&agent, Some(&sl)).context_pct, None);
    }

    #[test]
    fn derive_stats_uses_the_same_two_percent_drift_boundary_as_desktop() {
        let at = |held: u64| {
            let agent: Agent = serde_json::from_value(serde_json::json!({
                "session_id": "s", "mode": "responding",
                "usage": { "context_tokens": held, "context_limit": 1_000_000 }
            }))
            .unwrap();
            let sl = StatusLine {
                context_used_pct: Some(100.0),
                context_window_size: Some(200_000),
                ..Default::default()
            };
            derive_stats(&agent, Some(&sl)).context_pct
        };

        assert_eq!(
            at(204_000),
            Some(100.0),
            "the exact boundary still trusts 200K"
        );
        assert_eq!(at(204_001), Some(20.4001), "one token past rejects it");
    }

    /// VERSION SKEW, the whole reason `context_limit` is an `Option` here.
    ///
    /// A newer claudemon OMITS `context_limit` when it does not know the
    /// window (it is `skip_serializing_if = "Option::is_none"` on the daemon's
    /// `Usage`). While this field was a required `u64`, the missing key failed
    /// the whole `Usage` deserialize on an old TUI — so an upgraded daemon did
    /// not merely hide one context meter, it blanked model, cost and tokens
    /// for every session at once. The block must survive the absence, and the
    /// window must read as unknown rather than as a zero-width one.
    #[test]
    fn usage_survives_a_daemon_that_omits_the_context_window() {
        let agent: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "s",
            "mode": "responding",
            // No `context_limit` key at all — the new daemon's honest unknown.
            "usage": { "model": "gpt-5-codex", "context_tokens": 12_000, "cost_usd": 0.25 }
        }))
        .unwrap();
        let u = agent.usage.as_ref().expect("usage still deserializes");
        assert_eq!(u.model.as_deref(), Some("gpt-5-codex"));
        assert_eq!(u.context_tokens, 12_000, "tokens survive the missing key");
        assert!((u.cost_usd - 0.25).abs() < 1e-9, "cost survives it too");
        assert_eq!(u.context_limit, None, "unknown, not zero");
        // And the readout omits the percentage rather than dividing by nothing.
        assert_eq!(derive_stats(&agent, None).context_pct, None);
    }

    // ── the owner's canonical model facts ───────────────────────────────────

    /// Both spellings deserialize into the same fields: claudemon's own
    /// snake_case (`GET /sessions`, the `--direct` path) and the hub's
    /// camelCase projection (a bus row). Nothing about the session changes
    /// because it arrived by a different road.
    #[test]
    fn owner_selection_parses_in_both_wire_spellings() {
        let snake: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "s", "mode": "input",
            "requested_model": "opus[1m]",
            "requested_selection": { "model": "opus", "context_window": 1_000_000 },
            "resolved_context_window": 1_000_000
        }))
        .unwrap();
        let camel: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "s", "mode": "input",
            "requestedSelection": { "model": "opus", "contextWindow": 1_000_000 },
            "resolvedContextWindow": 1_000_000
        }))
        .unwrap();

        for a in [&snake, &camel] {
            let sel = a.requested_selection.as_ref().expect("selection");
            assert_eq!(sel.model.as_deref(), Some("opus"));
            assert_eq!(sel.context_window, Some(1_000_000));
            assert_eq!(a.resolved_context_window, Some(1_000_000));
        }
    }

    /// Absence is the common case and must stay silent: a daemon that predates
    /// the slice, and a session nobody pinned a selection on. A sparse
    /// selection (identity, no window) is preserved as such — this client never
    /// completes the pair from the resolved window sitting beside it.
    #[test]
    fn owner_selection_tolerates_absence_and_sparseness() {
        let bare: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "s", "mode": "input",
            "usage": { "model": "claude-opus-5", "context_tokens": 10, "context_limit": 200_000 }
        }))
        .unwrap();
        assert!(bare.requested_selection.is_none());
        assert_eq!(bare.resolved_context_window, None);
        assert_eq!(
            bare.owner_context_window(),
            Some(200_000),
            "the usage window still answers on its own"
        );

        let sparse: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "s", "mode": "input",
            "requested_selection": { "model": "opus" },
            "resolved_context_window": 200_000
        }))
        .unwrap();
        let sel = sparse.requested_selection.as_ref().expect("selection");
        assert_eq!(sel.model.as_deref(), Some("opus"));
        assert_eq!(sel.context_window, None, "unresolved stays unresolved");
    }

    /// The resolved window is a DENOMINATOR, and only that. It is the current
    /// canonical owner fact; `usage.context_limit` remains the compatibility
    /// fallback when the dedicated field is absent.
    #[test]
    fn resolved_window_is_a_display_denominator_when_usage_has_none() {
        let a: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "s", "mode": "responding",
            "resolved_context_window": 1_000_000,
            // The daemon's honest unknown: no `context_limit` key at all.
            "usage": { "model": "claude-opus-5", "context_tokens": 250_000, "cost_usd": 1.0 }
        }))
        .unwrap();
        assert_eq!(a.owner_context_window(), Some(1_000_000));
        assert_eq!(derive_stats(&a, None).context_pct, Some(25.0));

        // Nothing resolved anything: still unknown, never a guessed 200k.
        let unknown: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "s", "mode": "responding",
            "usage": { "model": "unknown-model", "context_tokens": 250_000 }
        }))
        .unwrap();
        assert_eq!(unknown.owner_context_window(), None);
        assert_eq!(derive_stats(&unknown, None).context_pct, None);

        // A request is NOT a resolution: a window that was asked for but never
        // resolved cannot become a denominator.
        let asked: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "s", "mode": "responding",
            "requested_selection": { "model": "opus", "context_window": 1_000_000 },
            "usage": { "model": "claude-opus-5", "context_tokens": 250_000 }
        }))
        .unwrap();
        assert_eq!(asked.owner_context_window(), None);
        assert_eq!(derive_stats(&asked, None).context_pct, None);

        // A sparse event may update only the dedicated fact while federation
        // retains the previous rich usage block. The new owner fact must not be
        // hidden by that stale compatibility value.
        let refreshed: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "s", "mode": "responding",
            "resolved_context_window": 1_000_000,
            "usage": {
                "model": "claude-opus-5",
                "context_tokens": 356_380,
                "context_limit": 200_000
            }
        }))
        .unwrap();
        assert_eq!(refreshed.owner_context_window(), Some(1_000_000));
        let pct = derive_stats(&refreshed, None).context_pct.unwrap();
        assert!((pct - 35.638).abs() < 1e-9, "pct={pct}");
    }

    /// The early-1M specimen, with the resolved window as the ONLY source of
    /// the denominator: 356,380 tokens held while Claude's status line still
    /// says 200,000 at 100%. The raw provider claim is what gets disproved (2%
    /// drift), and the resolved window is what the readout then measures
    /// against — it never rescues the contradicted pair, and never suppresses
    /// the contradiction check either.
    #[test]
    fn resolved_window_does_not_soften_the_disproved_status_pair() {
        let a: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "s", "mode": "responding",
            "requested_selection": { "model": "opus", "context_window": 1_000_000 },
            "resolved_context_window": 1_000_000,
            "usage": { "model": "claude-opus-5", "context_tokens": 356_380, "cost_usd": 1.0 }
        }))
        .unwrap();
        let sl: StatusLine = serde_json::from_value(serde_json::json!({
            "context_used_pct": 100.0,
            "context_window_size": 200_000
        }))
        .unwrap();

        let pct = derive_stats(&a, Some(&sl)).context_pct.unwrap();
        assert!((pct - 35.638).abs() < 1e-9, "pct={pct}");
        assert_eq!(
            sl.context_window_size,
            Some(200_000),
            "the provider's own claim is untouched evidence"
        );

        // The mirror image: a status pair the tokens do NOT disprove still
        // wins, even with a resolved window that disagrees with it.
        let truthful: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "s", "mode": "responding",
            "resolved_context_window": 1_000_000,
            "usage": { "model": "claude-opus-5", "context_tokens": 90_000 }
        }))
        .unwrap();
        let sl = StatusLine {
            context_used_pct: Some(45.0),
            context_window_size: Some(200_000),
            ..Default::default()
        };
        assert_eq!(
            derive_stats(&truthful, Some(&sl)).context_pct,
            Some(45.0),
            "an uncontradicted provider percentage remains authoritative"
        );
    }

    #[test]
    fn cache_report_prefers_the_itemized_split_and_omits_what_is_unreported() {
        let agent: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "s",
            "mode": "responding",
            "usage": { "model": "claude-opus-5", "context_tokens": 40_984,
                       "context_limit": 200_000, "cost_usd": 1.0,
                       "cache": { "fresh": 2, "write": 23_393, "read": 17_589 } }
        }))
        .unwrap();
        let c = cache_report(&agent, None).expect("itemized split");
        assert_eq!((c.fresh, c.write, c.read), (2, Some(23_393), 17_589));
        assert_eq!(c.total(), 40_984);
        let pct = c.hit_rate_pct().unwrap();
        assert!(
            (pct - 17_589.0 / 40_984.0 * 100.0).abs() < 1e-9,
            "pct={pct}"
        );

        // Codex: a cache-read subset of the input, and nothing about writes.
        // `write` stays None so the detail pane drops the figure rather than
        // claiming the session wrote nothing.
        let bare: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "s", "mode": "responding"
        }))
        .unwrap();
        let sl = StatusLine {
            total_input_tokens: Some(4_402_946),
            cached_input_tokens: Some(3_733_376),
            ..Default::default()
        };
        let c = cache_report(&bare, Some(&sl)).expect("codex split");
        assert_eq!((c.fresh, c.write, c.read), (669_570, None, 3_733_376));

        // Nothing reported → no readout at all.
        assert!(cache_report(&bare, None).is_none());
        assert!(cache_report(
            &bare,
            Some(&StatusLine {
                total_input_tokens: Some(50_000),
                ..Default::default()
            })
        )
        .is_none());

        // A reported-but-empty split has no hit rate: the denominator is zero,
        // which makes the share undefined rather than 0%.
        let empty = CacheReport {
            fresh: 0,
            write: Some(0),
            read: 0,
        };
        assert!(empty.hit_rate_pct().is_none());
    }

    #[test]
    fn conversation_groups_turns_and_attaches_tool_results() {
        let v = serde_json::json!({ "items": [
            { "kind": "user_message", "text": "do it" },
            { "kind": "assistant_text", "text": "on it" },
            { "kind": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "ls"} },
            { "kind": "tool_result", "tool_use_id": "t1", "content": "a\nb\nc", "is_error": false },
            { "kind": "usage", "usage": {} },
            { "kind": "tool_use", "id": "t2", "name": "Edit", "input": {"file_path": "/x.rs"} },
            { "kind": "tool_result", "tool_use_id": "t2", "content": "boom", "is_error": true },
        ]});
        let turns = turns_from_conversation(&v, &Transport::Pty);
        assert_eq!(
            turns.len(),
            2,
            "one user turn, one coalesced assistant turn"
        );
        assert_eq!(turns[0].role, Role::User);
        assert_eq!(turns[1].role, Role::Assistant);
        // assistant turn: text + 2 tools (usage skipped, results attached, not parts)
        let parts = &turns[1].parts;
        assert_eq!(parts.len(), 3);
        match &parts[1] {
            Part::Tool { name, result, .. } => {
                assert_eq!(name, "Bash");
                assert_eq!(result.as_deref(), Some("a\nb\nc"));
            }
            other => panic!("expected Bash tool, got {other:?}"),
        }
        match &parts[2] {
            Part::Tool { name, result, .. } => {
                assert_eq!(name, "Edit");
                assert_eq!(result.as_deref(), Some("error: boom"), "errors prefixed");
            }
            other => panic!("expected Edit tool, got {other:?}"),
        }
    }

    #[test]
    fn slash_command_items_render_as_user_command_line_plus_output_row() {
        let v = serde_json::json!({ "items": [
            // Stream driver echo + tailer parse of the same run — deduped.
            { "kind": "slash_command", "name": "context" },
            { "kind": "slash_command", "name": "context",
              "timestamp": "2026-07-14T10:00:01Z" },
            { "kind": "command_output", "output": "## Context Usage\n24.5k", "is_error": false },
        ]});
        let turns = turns_from_conversation(&v, &Transport::Stream);
        assert_eq!(turns.len(), 2, "one user turn, one output row");
        assert_eq!(turns[0].role, Role::User);
        assert_eq!(turns[0].parts.len(), 1, "echo pair deduped");
        assert!(matches!(&turns[0].parts[0], Part::Text(t) if t == "/context"));
        match &turns[1].parts[0] {
            Part::Tool { name, result, .. } => {
                assert_eq!(name, "command output");
                assert_eq!(result.as_deref(), Some("## Context Usage\n24.5k"));
            }
            other => panic!("expected command output row, got {other:?}"),
        }
        // Args make it a distinct run, and stderr gets the error prefix.
        let v = serde_json::json!({ "items": [
            { "kind": "slash_command", "name": "btw", "args": "ready?" },
            { "kind": "command_output", "output": "nope", "is_error": true },
        ]});
        let turns = turns_from_conversation(&v, &Transport::Pty);
        assert!(matches!(&turns[0].parts[0], Part::Text(t) if t == "/btw ready?"));
        assert!(matches!(
            &turns[1].parts[0],
            Part::Tool { result: Some(r), .. } if r == "error: nope"
        ));
    }

    #[test]
    fn codex_conversation_folds_to_tool_parts_with_edits_and_argv_summary() {
        // Pins the claudemon→TUI wire contract for codex stream-transport tool
        // calls: arguments ride under `input`, `apply_patch` carries a string
        // `diff` (not just per-file `changes[]`), and `shell` sends argv.
        let v = serde_json::json!({ "items": [
            { "kind": "tool_use", "id": "c1", "name": "apply_patch",
              "input": {
                  "path": "src/a.rs",
                  "diff": "@@ -1,2 +1,2 @@\n-let x = 1;\n+let x = 2;\n",
                  "changes": [{ "path": "src/a.rs", "kind": "update" }]
              } },
            { "kind": "tool_use", "id": "c2", "name": "shell",
              "input": { "command": ["bash", "-c", "ls"] } },
            { "kind": "tool_result", "tool_use_id": "c2", "content": "a.rs", "is_error": false },
        ]});
        let turns = turns_from_conversation(&v, &Transport::Stream);
        assert_eq!(turns.len(), 1, "one coalesced assistant turn");
        let parts = &turns[0].parts;
        assert_eq!(parts.len(), 2);
        match &parts[0] {
            Part::Tool {
                name,
                summary,
                result,
                edits,
                ..
            } => {
                assert_eq!(name, "apply_patch");
                assert_eq!(summary, "src/a.rs");
                assert_eq!(
                    edits,
                    &vec![("let x = 1;\n".to_string(), "let x = 2;\n".to_string())],
                    "the unified `diff` folds into colored-diff pairs"
                );
                assert!(result.is_none(), "the result belongs to the shell call");
            }
            other => panic!("expected apply_patch tool, got {other:?}"),
        }
        match &parts[1] {
            Part::Tool {
                name,
                summary,
                result,
                edits,
                ..
            } => {
                assert_eq!(name, "shell");
                assert_eq!(summary, "bash -c ls", "argv arrays join into a summary");
                assert_eq!(
                    result.as_deref(),
                    Some("a.rs"),
                    "result keyed by tool_use_id"
                );
                assert!(edits.is_empty());
            }
            other => panic!("expected shell tool, got {other:?}"),
        }
    }

    #[test]
    fn conversation_filters_injected_meta_user_text() {
        let v = serde_json::json!({ "items": [
            { "kind": "user_message", "text": "<system-reminder>noise</system-reminder>" },
            { "kind": "user_message", "text": "real" },
        ]});
        let turns = turns_from_conversation(&v, &Transport::Pty);
        assert_eq!(turns.len(), 1);
        assert!(matches!(&turns[0].parts[0], Part::Text(t) if t == "real"));
    }

    #[test]
    fn transport_wire_field_parses_and_defaults_to_pty() {
        let a: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "x", "mode": "input", "transport": "stream"
        }))
        .unwrap();
        assert_eq!(a.transport, "stream");
        assert!(a.is_stream());

        // Absent transport (older daemon / PTY session) defaults to "pty".
        let a: Agent = serde_json::from_value(serde_json::json!({
            "session_id": "y", "mode": "input"
        }))
        .unwrap();
        assert_eq!(a.transport, "pty");
        assert!(!a.is_stream());
    }

    #[test]
    fn redelivered_tool_use_dedups_by_id() {
        // Transcript compaction / resume replays re-deliver the same call; ids
        // are globally unique, so the second occurrence folds into nothing.
        let v = serde_json::json!({ "items": [
            { "kind": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "ls"} },
            { "kind": "tool_result", "tool_use_id": "toolu_1", "content": "ok" },
            { "kind": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "ls"} },
            { "kind": "tool_use", "id": "toolu_2", "name": "Read", "input": {"file_path": "/f"} },
        ]});
        let turns = turns_from_conversation(&v, &Transport::Pty);
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].parts.len(), 2, "the duplicate call is dropped");
        assert!(matches!(&turns[0].parts[0], Part::Tool { name, .. } if name == "Bash"));
        assert!(matches!(&turns[0].parts[1], Part::Tool { name, .. } if name == "Read"));
    }

    #[test]
    fn a_later_turns_call_under_the_same_id_is_shown_with_its_own_result() {
        let turn = |n: &str| {
            [
                serde_json::json!({ "kind": "user_message", "text": n }),
                serde_json::json!({ "kind": "tool_use", "id": "call_0", "name": "Bash", "input": {"command": n} }),
                serde_json::json!({ "kind": "tool_result", "tool_use_id": "call_0", "content": n }),
            ]
        };
        let items = [turn("one"), turn("two")].concat();
        let v = serde_json::json!({ "items": items });
        let turns = turns_from_conversation(&v, &Transport::Stream);
        let results: Vec<_> = turns
            .iter()
            .flat_map(|turn| &turn.parts)
            .filter_map(|part| match part {
                Part::Tool { result, .. } => result.as_deref(),
                _ => None,
            })
            .collect();
        assert_eq!(results, ["one", "two"]);
    }

    #[test]
    fn stream_transport_concats_fragments_verbatim() {
        // Stream sessions store per-token fragments; they must join into ONE
        // text part with no per-fragment trimming ("Hello" + " " + "world").
        let v = serde_json::json!({ "items": [
            { "kind": "assistant_text", "text": "Hel" },
            { "kind": "assistant_text", "text": "lo" },
            { "kind": "assistant_text", "text": " " },
            { "kind": "assistant_text", "text": "world" },
            { "kind": "assistant_text", "text": "\n" },
        ]});
        let turns = turns_from_conversation(&v, &Transport::Stream);
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].parts.len(), 1, "fragments coalesce into one part");
        assert!(
            matches!(&turns[0].parts[0], Part::Text(t) if t == "Hello world"),
            "verbatim concat, trimmed once at the end: {:?}",
            turns[0].parts[0]
        );
    }

    #[test]
    fn stream_fragments_split_on_intervening_items() {
        // A tool call between text runs is a real boundary — two text parts.
        let v = serde_json::json!({ "items": [
            { "kind": "assistant_text", "text": "first " },
            { "kind": "assistant_text", "text": "message" },
            { "kind": "tool_use", "id": "t1", "name": "Bash", "input": {} },
            { "kind": "assistant_text", "text": "second" },
        ]});
        let turns = turns_from_conversation(&v, &Transport::Stream);
        let parts = &turns[0].parts;
        assert_eq!(parts.len(), 3);
        assert!(matches!(&parts[0], Part::Text(t) if t == "first message"));
        assert!(matches!(&parts[2], Part::Text(t) if t == "second"));
    }

    #[test]
    fn pty_transport_joins_whole_blocks_with_a_blank_line() {
        let v = serde_json::json!({ "items": [
            { "kind": "assistant_text", "text": "block one\n" },
            { "kind": "assistant_text", "text": "  block two  " },
        ]});
        let turns = turns_from_conversation(&v, &Transport::Pty);
        assert_eq!(turns[0].parts.len(), 1, "blocks coalesce into one part");
        assert!(
            matches!(&turns[0].parts[0], Part::Text(t) if t == "block one\n\nblock two"),
            "got {:?}",
            turns[0].parts[0]
        );
    }

    #[test]
    fn usage_items_do_not_break_pty_block_coalescing() {
        // Real PTY conversations interleave a usage item before every
        // assistant row's text; it's ignored, not a text-run boundary.
        let v = serde_json::json!({ "items": [
            { "kind": "usage", "usage": {"input_tokens": 1} },
            { "kind": "assistant_text", "text": "para one" },
            { "kind": "usage", "usage": {"input_tokens": 2} },
            { "kind": "assistant_text", "text": "para two" },
        ]});
        let turns = turns_from_conversation(&v, &Transport::Pty);
        assert_eq!(turns[0].parts.len(), 1, "blocks coalesce across usage");
        assert!(
            matches!(&turns[0].parts[0], Part::Text(t) if t == "para one\n\npara two"),
            "got {:?}",
            turns[0].parts[0]
        );
    }

    #[test]
    fn edit_and_multiedit_inputs_carry_diff_pairs() {
        let v = serde_json::json!({ "items": [
            { "kind": "tool_use", "id": "e1", "name": "Edit",
              "input": {"file_path": "/a.rs", "old_string": "foo", "new_string": "bar"} },
            { "kind": "tool_use", "id": "e2", "name": "MultiEdit",
              "input": {"file_path": "/b.rs", "edits": [
                  {"old_string": "x", "new_string": "y"},
                  {"old_string": "p", "new_string": "q"}
              ]} },
            { "kind": "tool_use", "id": "e3", "name": "Bash", "input": {"command": "ls"} },
        ]});
        let turns = turns_from_conversation(&v, &Transport::Pty);
        let parts = &turns[0].parts;
        match &parts[0] {
            Part::Tool { edits, .. } => assert_eq!(edits, &[("foo".into(), "bar".into())]),
            other => panic!("expected Edit tool, got {other:?}"),
        }
        match &parts[1] {
            Part::Tool { edits, .. } => assert_eq!(
                edits,
                &[("x".to_string(), "y".to_string()), ("p".into(), "q".into())]
            ),
            other => panic!("expected MultiEdit tool, got {other:?}"),
        }
        match &parts[2] {
            Part::Tool { edits, .. } => assert!(edits.is_empty(), "Bash carries no diff"),
            other => panic!("expected Bash tool, got {other:?}"),
        }
    }

    #[test]
    fn derive_stats_empty_when_nothing_known() {
        let agent: Agent =
            serde_json::from_value(serde_json::json!({ "session_id": "s" })).unwrap();
        let d = derive_stats(&agent, None);
        assert!(d.model.is_none() && d.context_pct.is_none() && d.cost.is_none());
    }

    #[test]
    fn parses_pending_approval() {
        let json = serde_json::json!({
            "session_id": "x", "mode": "approval",
            "pending": {"kind": "approval", "tool": "Bash",
                        "raw": {"tool_input": {"command": "ls -la"}}}
        });
        let a: Agent = serde_json::from_value(json).unwrap();
        assert!(a.is_waiting());
        let (tool, raw) = a.approval().expect("approval present");
        assert_eq!(tool, "Bash");
        assert_eq!(raw["tool_input"]["command"], "ls -la");
    }

    #[test]
    fn parses_pending_question() {
        let json = serde_json::json!({
            "session_id": "x", "mode": "question",
            "pending": {"kind": "question", "questions": [
                {"question": "Which?", "header": "Pick", "multi_select": false,
                 "options": [{"label": "A"}, {"label": "B", "description": "the b one"}]}
            ]}
        });
        let a: Agent = serde_json::from_value(json).unwrap();
        assert!(a.has_question());
        let qs = a.questions().unwrap();
        assert_eq!(qs[0].options.len(), 2);
        assert_eq!(qs[0].options[1].description.as_deref(), Some("the b one"));
    }

    // ── agent-mode contract characterization ────────────────────────────────
    // These tests pin the is_waiting / is_busy / state() behavior for every
    // mode that claudemon can emit, now that mode is the kernel's SessionMode.

    fn agent_with_mode(mode: &str) -> Agent {
        serde_json::from_value(serde_json::json!({
            "session_id": "test",
            "mode": mode
        }))
        .unwrap()
    }

    #[test]
    fn a_turn_that_did_not_finish_says_so() {
        let shown = |mode: &str, outcome: &str| {
            let a: Agent = serde_json::from_value(serde_json::json!({
                "session_id": "s", "mode": mode,
                "last_turn": {"outcome": outcome, "at": 1}}))
            .unwrap();
            a.display_state().to_owned()
        };
        for (outcome, idle, over) in [
            ("finished", "input", "stopped"),
            ("failed", "failed", "failed"),
            ("sign_in", "failed", "failed"),
            ("limit", "limit", "limit"),
            ("interrupted", "interrupted", "interrupted"),
            ("blocked", "blocked", "blocked"),
            ("stopped", "input", "stopped"),
            ("of a newer daemon", "input", "stopped"),
        ] {
            assert_eq!(shown("input", outcome), idle, "{outcome}");
            assert_eq!(shown("stopped", outcome), over, "{outcome}");
            assert_eq!(shown("responding", outcome), "responding", "{outcome}");
        }
    }

    #[test]
    fn a_silent_turn_and_a_held_site_say_so() {
        let mut a: Agent = serde_json::from_value(
            serde_json::json!({"session_id": "s", "mode": "responding", "quiet_since": 5}),
        )
        .unwrap();
        assert_eq!((a.display_state(), a.is_waiting()), ("no activity", false));
        a.site = Some("https://a.test".into());
        assert_eq!((a.display_state(), a.is_waiting()), ("needs site", true));
        a.mode = SessionMode::Stopped;
        assert!(!a.is_waiting());
    }

    /// "input" — its turn is over; the user may answer, or not.
    #[test]
    fn mode_input_is_neither_waiting_nor_busy() {
        let a = agent_with_mode("input");
        assert!(!a.is_waiting(), "a finished turn waits for nothing");
        assert!(!a.is_busy(), "input must not be busy");
        assert_eq!(a.state(), "input");
    }

    /// "approval" — Claude wants to run a tool and needs a y/n.
    #[test]
    fn mode_approval_is_waiting_not_busy() {
        let a = agent_with_mode("approval");
        assert!(a.is_waiting(), "approval must be waiting");
        assert!(!a.is_busy(), "approval must not be busy");
        assert_eq!(a.state(), "approval");
    }

    /// "question" — Claude asked the user a structured question.
    #[test]
    fn mode_question_is_waiting_not_busy() {
        let a = agent_with_mode("question");
        assert!(a.is_waiting(), "question must be waiting");
        assert!(!a.is_busy(), "question must not be busy");
        assert_eq!(a.state(), "question");
    }

    /// "responding" — Claude is actively generating a turn.
    #[test]
    fn mode_responding_is_busy_not_waiting() {
        let a = agent_with_mode("responding");
        assert!(a.is_busy(), "responding must be busy");
        assert!(!a.is_waiting(), "responding must not be waiting");
        assert_eq!(a.state(), "responding");
    }

    /// "stopped" — session is finished / Claude process exited.
    #[test]
    fn mode_stopped_is_neither_waiting_nor_busy() {
        let a = agent_with_mode("stopped");
        assert!(!a.is_waiting(), "stopped must not be waiting");
        assert!(!a.is_busy(), "stopped must not be busy");
        assert_eq!(a.state(), "stopped");
    }

    /// Absent mode field — #[serde(default)] yields SessionMode::Unknown, so
    /// state() returns "unknown".
    #[test]
    fn mode_empty_state_is_unknown() {
        let a: Agent = serde_json::from_value(serde_json::json!({"session_id": "t"})).unwrap();
        assert_eq!(
            a.state(),
            "unknown",
            "absent mode yields 'unknown' from state()"
        );
        assert!(!a.is_waiting());
        assert!(!a.is_busy());
    }

    /// An explicit empty string or an unrecognised mode (e.g. a future value
    /// the daemon emits) maps to SessionMode::Other, which
    /// state() renders as "other". It is neither waiting nor busy.
    #[test]
    fn mode_unknown_string_maps_to_other() {
        // Explicit empty string falls to SessionMode::Other.
        let a_empty = agent_with_mode("");
        assert_eq!(a_empty.state(), "other");
        assert!(!a_empty.is_waiting());
        assert!(!a_empty.is_busy());

        // An arbitrary future mode string also maps to SessionMode::Other.
        let a = agent_with_mode("future_mode");
        assert_eq!(a.state(), "other");
        assert!(!a.is_waiting());
        assert!(!a.is_busy());
    }

    /// Exhaustive table confirming the three-way classification for all known
    /// daemon-emitted modes.  Each tuple: (mode, is_waiting, is_busy).
    #[test]
    fn mode_classification_table() {
        let cases: &[(&str, bool, bool)] = &[
            ("input", false, false),
            ("approval", true, false),
            ("question", true, false),
            ("responding", false, true),
            ("stopped", false, false),
        ];
        for (mode, want_waiting, want_busy) in cases {
            let a = agent_with_mode(mode);
            assert_eq!(
                a.is_waiting(),
                *want_waiting,
                "is_waiting mismatch for mode={mode:?}"
            );
            assert_eq!(
                a.is_busy(),
                *want_busy,
                "is_busy mismatch for mode={mode:?}"
            );
        }
    }

    /// The daemon folds streamed assistant text into one retained item while
    /// `seq` counts every fragment, so a snapshot's item count is not its
    /// sequence. Deriving it from the count made every subsequent delta read as
    /// a gap — and the resync that followed restored the same wrong number.
    #[test]
    fn adopt_snapshot_takes_the_daemons_seq_not_the_item_count() {
        let mut fold = ConvFold::new(true);
        fold.adopt_snapshot(&serde_json::json!({
            "seq": 51,
            "first_seq": 1,
            "items": [
                { "kind": "user_message", "text": "go" },
                { "kind": "assistant_text", "text": "a reply built from 50 chunks" }
            ]
        }));
        assert_eq!(
            fold.seq, 51,
            "not 2, which is what the item count would give"
        );

        // The next delta continues from 51 and must apply, not read as a gap.
        let applied = fold.apply_delta(
            52,
            false,
            &[serde_json::json!({ "kind": "assistant_text", "text": "more" })],
        );
        assert!(applied, "a contiguous delta must not trigger a resync");
    }

    #[test]
    fn another_agents_message_is_its_own_turn_named_for_it() {
        let turns = turns_from_conversation(
            &serde_json::json!({"items": [
                {"kind": "user_message", "text": "go on"},
                {"kind": "user_message", "text": "[fleet] session:j1 (Juno, the user's assistant) says:\nRun it again."},
            ]}),
            &Transport::Pty,
        );
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].from, None);
        assert_eq!(turns[1].from.as_deref(), Some("Juno"));
        assert!(matches!(&turns[1].parts[..], [Part::Text(t)] if t == "Run it again."));
    }

    /// A daemon too old to send `seq` still works off the item count.
    #[test]
    fn adopt_snapshot_falls_back_to_the_item_count() {
        let mut fold = ConvFold::new(true);
        fold.adopt_snapshot(&serde_json::json!({
            "items": [{ "kind": "user_message", "text": "go" }]
        }));
        assert_eq!(fold.seq, 1);
    }
}

#[cfg(test)]
mod execution_engine_tests {
    use super::*;
    #[test]
    fn daemon_and_hub_metadata_are_additive_and_preserve_unavailable() {
        for field in ["execution_engine", "executionEngine"] {
            let fixture: serde_json::Value =
                serde_json::from_str(include_str!("../../../contracts/execution-engine-v1.json"))
                    .unwrap();
            let row = serde_json::json!({"session_id":"engine", field: fixture["metadata"]});
            let agent: Agent = serde_json::from_value(row).unwrap();
            let engine = agent.execution_engine.unwrap();
            assert_eq!(engine.id, "claudemon-v1");
            assert_eq!(engine.api_version, 1);
            assert_eq!(engine.implementation_version, "1");
            assert_eq!(engine.generation, 4);
            assert_eq!(engine.readiness, "unavailable");
        }
        let old: Agent = serde_json::from_str(r#"{"session_id":"old"}"#).unwrap();
        assert!(old.execution_engine.is_none());
    }
}
