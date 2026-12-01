//! Provider adapters for non-Claude coding agents. See
//! docs/multi-agent-providers.md.
//!
//! Each adapter drives an agent's native machine interface (OpenCode's
//! `serve` HTTP+SSE, Codex's `app-server` JSON-RPC) and translates its events
//! into claudemon's existing session model — `SessionState` (mode / pending),
//! the conversation delta stream, and the status line (model / usage / cost) —
//! so the hub bus, renderer, and Fleet Deck observe every provider identically
//! to a Claude session.
//!
//! The translation is split into a *pure* per-provider layer (native event →
//! [`AgentUpdate`]s, unit-tested) and a shared *apply* layer ([`apply_updates`])
//! that drives the stores. The live process/transport clients live in each
//! provider module.

pub mod adapter;
pub mod antigravity;
pub mod antigravity_artifacts;
pub mod antigravity_usage;
pub mod claude_pty;
pub(crate) mod claude_status;
pub mod claude_stream;
pub mod codex;
mod codex_extras;
pub mod codex_rollout;
pub(crate) mod codex_status;
pub(crate) mod codex_terminal_logs;
pub mod codex_usage;
pub mod copilot;
pub mod copilot_usage;
pub(crate) mod elicitation;
pub mod opencode;
pub mod pi;

/// Workspacer MCP facade wiring for a managed supervisor: the facade MCP server
/// URL to register with the provider, and the launch's role instructions (a
/// system prompt where the provider has one, else prepended to the agent's
/// first turn: see `adapter::ProviderAdapter::prepends_instructions`). Both
/// `None` for a normal (non-supervisor) agent.
#[derive(Clone, Default)]
pub struct Facade {
    pub mcp_url: Option<String>,
    pub instructions: Option<String>,
}

use std::collections::HashMap;
use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use portable_pty::PtySize;
use serde_json::Value;
use time::OffsetDateTime;
use tokio::sync::mpsc;

use crate::protocol::{Signal, WrapperMessage};
use crate::session::conversation::ConversationItem;
use crate::session::state::{
    Capabilities, ContextHealth, ContextUsageState, Pending, PendingOwner, PendingWrite, Plan,
    PlanStatus, PlanStep, SessionMode, StatusLine, SubagentUpdate,
};
use crate::session::store::WrapperHandle;
use crate::session::{ConversationStore, SessionStore};
use crate::wrapper::pty;

/// One selectable model for a managed provider, as surfaced by the spawn
/// dialog's model picker. `id` is the value passed back as the model override
/// (the provider's own id format); `label` is the human display name; `default`
/// marks the provider's out-of-the-box choice. `effort_levels` carries the
/// model-specific reasoning-effort ids when the provider reports them (Codex's
/// `model/list` does); an empty list means the provider supplied no metadata.
/// `default_effort` is the level that applies when the session passes no effort
/// override — Codex reports it per model (`defaultReasoningEffort`), which is
/// what lets the composer's "Default" row name the level it resolves to instead
/// of leaving it a blank. Populated by each provider's `list_models`
/// (live-queried from the CLI/server at pick time).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub default: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effort_levels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    /// Raw installed-catalog capacity metadata. These are capability facts,
    /// never the active session denominator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_context_window_percent: Option<u64>,
}

// ── Model-list cache ─────────────────────────────────────────────────────────
//
// Listing a managed provider's models means shelling out (a throwaway
// `codex app-server`, `opencode models`, a Pi RPC), so we don't want to do it on
// every picker-open — and those interfaces are version-fragile, so we keep the
// last-known-good list to serve if a later query fails rather than showing an
// empty picker. Keyed by "<provider>:<bin>" so different binaries don't collide.

struct ModelCacheEntry {
    /// When it was listed; `None` for a list read back from disk, which is
    /// served as stale until this run lists again.
    at: Option<std::time::Instant>,
    models: Vec<ModelInfo>,
}
static MODEL_CACHE: once_cell::sync::Lazy<
    std::sync::Mutex<std::collections::HashMap<String, ModelCacheEntry>>,
> = once_cell::sync::Lazy::new(|| {
    let saved = MODEL_CACHE_FILE
        .get()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<HashMap<String, Vec<ModelInfo>>>(&bytes).ok())
        .unwrap_or_default();
    std::sync::Mutex::new(
        saved
            .into_iter()
            .map(|(key, models)| (key, ModelCacheEntry { at: None, models }))
            .collect(),
    )
});
/// Where listed models survive a restart, so the first picker-open after one
/// shows the last list at once instead of waiting on a provider boot.
static MODEL_CACHE_FILE: once_cell::sync::OnceCell<std::path::PathBuf> =
    once_cell::sync::OnceCell::new();

/// Persist model lists in `path`. Call once at daemon start, before any list.
pub fn persist_models_at(path: std::path::PathBuf) {
    let _ = MODEL_CACHE_FILE.set(path);
}

fn save_model_cache(cache: &HashMap<String, ModelCacheEntry>) {
    let Some(path) = MODEL_CACHE_FILE.get() else {
        return;
    };
    let lists: HashMap<&String, &Vec<ModelInfo>> = cache
        .iter()
        .map(|(key, entry)| (key, &entry.models))
        .collect();
    let Ok(bytes) = serde_json::to_vec(&lists) else {
        return;
    };
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    if std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}
const MODEL_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(600);
type ModelFetchResult = Result<Vec<ModelInfo>, String>;
type ModelFetch = tokio::sync::Mutex<Option<ModelFetchResult>>;
// Weak entries live only as long as an overlapping group of callers. Share
// failures as well as successes, without poisoning future retries or keeping
// arbitrary request keys alive forever. Cancellation releases the async lock:
// the next waiter takes over the query rather than waiting on a lost notifier.
static MODEL_FETCHES: once_cell::sync::Lazy<
    std::sync::Mutex<HashMap<String, std::sync::Weak<ModelFetch>>>,
> = once_cell::sync::Lazy::new(|| std::sync::Mutex::new(HashMap::new()));

fn model_fetch(key: &str) -> Arc<ModelFetch> {
    let mut fetches = MODEL_FETCHES.lock().unwrap_or_else(|e| e.into_inner());
    fetches.retain(|_, fetch| fetch.strong_count() != 0);
    if let Some(fetch) = fetches.get(key).and_then(std::sync::Weak::upgrade) {
        return fetch;
    }
    let fetch = Arc::new(tokio::sync::Mutex::new(None));
    fetches.insert(key.to_owned(), Arc::downgrade(&fetch));
    fetch
}

/// Cached models for `key`, if present and — when `max_age` is given — younger
/// than it. `None` age means "any age" (the stale last-known-good fallback).
fn model_cache_get(key: &str, max_age: Option<std::time::Duration>) -> Option<Vec<ModelInfo>> {
    let cache = MODEL_CACHE.lock().ok()?;
    let entry = cache.get(key)?;
    match (max_age, entry.at) {
        (Some(_), None) => None,
        (Some(ttl), Some(at)) if at.elapsed() > ttl => None,
        _ => Some(entry.models.clone()),
    }
}

fn model_cache_put(key: &str, models: &[ModelInfo]) {
    if let Ok(mut cache) = MODEL_CACHE.lock() {
        let changed = cache.get(key).is_none_or(|entry| entry.models != models);
        cache.insert(
            key.to_string(),
            ModelCacheEntry {
                at: Some(std::time::Instant::now()),
                models: models.to_vec(),
            },
        );
        if changed {
            save_model_cache(&cache);
        }
    }
}

/// [`cached_or_fetch`], except that a stale list is served at once while one
/// refresh runs in the background. Only a key never listed (in this run or a
/// saved one) waits on the provider.
pub(crate) async fn cached_or_refresh(
    key: String,
    fetch: impl std::future::Future<Output = anyhow::Result<Vec<ModelInfo>>> + Send + 'static,
) -> anyhow::Result<Vec<ModelInfo>> {
    let stale = model_cache_get(&key, Some(MODEL_CACHE_TTL))
        .is_none()
        .then(|| model_cache_get(&key, None))
        .flatten();
    match (stale, tokio::runtime::Handle::try_current()) {
        (Some(stale), Ok(runtime)) => {
            runtime.spawn(async move {
                if let Err(err) = cached_or_fetch(key.clone(), fetch).await {
                    tracing::debug!(?err, key, "background model list refresh failed");
                }
            });
            Ok(stale)
        }
        _ => cached_or_fetch(key, fetch).await,
    }
}

/// Wrap a provider's live model query with the shared cache: serve a fresh cache
/// hit without running `fetch`; on a miss run it and cache the result; if it
/// fails, serve the last-known-good cached list (never inventing ids) and only
/// error when we've never listed for this key. `fetch` is the query future — for
/// an `async fn` it's a no-op until awaited, so constructing it on a cache hit is
/// free.
pub(crate) async fn cached_or_fetch(
    key: String,
    fetch: impl std::future::Future<Output = anyhow::Result<Vec<ModelInfo>>>,
) -> anyhow::Result<Vec<ModelInfo>> {
    if let Some(models) = model_cache_get(&key, Some(MODEL_CACHE_TTL)) {
        return Ok(models);
    }
    let shared = model_fetch(&key);
    let mut completed = shared.lock().await;
    if let Some(result) = completed.as_ref() {
        return result.clone().map_err(anyhow::Error::msg);
    }
    // A previous group may have populated the cache between the fast-path
    // check and acquiring this key's lock.
    if let Some(models) = model_cache_get(&key, Some(MODEL_CACHE_TTL)) {
        return Ok(models);
    }
    let result = match fetch.await {
        Ok(models) => {
            model_cache_put(&key, &models);
            Ok(models)
        }
        Err(err) => match model_cache_get(&key, None) {
            Some(models) => {
                tracing::warn!(
                    ?err,
                    key,
                    "model list failed; serving last-known-good cached models"
                );
                Ok(models)
            }
            None => Err(err),
        },
    };
    *completed = Some(
        result
            .as_ref()
            .map(Clone::clone)
            .map_err(|err| format!("{err:#}")),
    );
    result
}

/// A typed update distilled from one native provider event, in the common
/// vocabulary every adapter maps onto. Several can come from a single event
/// (e.g. a streamed text chunk is both "the agent is busy" and "here's text").
#[derive(Debug, Clone, PartialEq)]
pub enum AgentUpdate {
    /// The agent finished responding — session is ready for input.
    Idle,
    /// The agent is actively producing output.
    Busy,
    /// A permission/approval request is outstanding (waiting on the user). `id`
    /// is the provider's permission/request identifier, needed to forward the
    /// decision back (OpenCode permission reply); None when the transport
    /// already carries the id out of band (Codex JSON-RPC request id).
    PermissionPending {
        id: Option<String>,
        tool: Option<String>,
        summary: Option<String>,
        /// The provider's raw request payload, so the GUI can render the full
        /// approval detail (argv, diff, dialog fields) the way it does for
        /// Claude hook approvals. `Value::Null` when the adapter has no richer
        /// payload than the tool/summary it already carries.
        raw: Value,
    },
    /// A chunk of assistant text to append to the conversation.
    AssistantText(String),
    /// A driver-authored notice for the conversation (never coalesced with
    /// the agent's text) — [`ConversationItem::AssistantNotice`].
    Notice(String),
    /// A complete assistant message that asks the user questions without
    /// blocking the turn (Codex `request_user_input_async`). Lands as
    /// [`ConversationItem::AssistantQuestions`]; never parks a pending card.
    AssistantQuestions {
        text: String,
        questions: Vec<crate::session::conversation::AsyncQuestion>,
        item_id: Option<String>,
    },
    /// A user message echoed back by the server.
    UserText(String),
    /// A fragment of the model's reasoning for the block `item_id` — lands as
    /// a [`ConversationItem::Reasoning`] fragment (never assistant text).
    /// `complete` marks the provider's finished copy of a block (Codex's
    /// completed `reasoning` item): it is dropped when deltas for the same
    /// id already streamed, so the block is never shown twice.
    Reasoning {
        item_id: String,
        text: String,
        complete: bool,
    },
    /// The provider started (`true`) or finished (`false`) compacting the
    /// conversation — the session row's `compacting` flag. A finish without
    /// a boundary (a failed compaction) only clears the flag.
    Compacting(bool),
    /// A compaction boundary: a [`ConversationItem::Compaction`] item, the
    /// row's `compaction_count`/`last_compact_at`, and `compacting` cleared.
    /// `legacy` marks a provider's deprecated duplicate report (Codex's
    /// `thread/compacted`), dropped when this turn already has a boundary.
    Compacted {
        trigger: Option<String>,
        pre_tokens: Option<u64>,
        post_tokens: Option<u64>,
        legacy: bool,
    },
    /// A tool invocation.
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    /// The result of a tool invocation, joined to its `ToolUse` by id so the GUI
    /// can render the call and its output as one card.
    ToolResult {
        tool_use_id: String,
        content: String,
        is_error: bool,
    },
    /// Token/cost telemetry for the session.
    Usage {
        model: Option<String>,
        input_tokens: Option<u64>,
        output_tokens: Option<u64>,
        /// Cache-read subset of `input_tokens` (cumulative, like it). Only
        /// matters to providers without a native cost figure — cache reads
        /// bill at a much lower rate, so the estimate needs the split.
        cached_input_tokens: Option<u64>,
        cost_usd: Option<f64>,
        /// Tokens currently occupying the model's context window (the latest
        /// turn's total, including cache) — NOT cumulative like input/output.
        context_tokens: Option<u64>,
        /// The model's context window size, when the provider reports it.
        /// Absent → [`context_window_for`] falls back to a table by model id.
        context_window: Option<u64>,
    },
    /// The account's rolling rate-limit windows, when the provider reports them
    /// (Codex does; Claude's stream `rate_limit_event` does) — same meaning as
    /// the fields Claude's statusLine carries. `monthly` is the overage/credit
    /// window (Claude's `overage` `rateLimitType`); providers without one leave
    /// it `None`.
    RateLimits {
        five_hour_pct: Option<f64>,
        five_hour_resets_at: Option<i64>,
        /// The window's length in minutes, when it is known: Codex reports it
        /// per window, Claude's is implied by the window's name. `None` means
        /// "not reported", and clients render the window without a duration.
        five_hour_window_minutes: Option<u64>,
        seven_day_pct: Option<f64>,
        seven_day_resets_at: Option<i64>,
        seven_day_window_minutes: Option<u64>,
        monthly_pct: Option<f64>,
        monthly_resets_at: Option<i64>,
        monthly_window_minutes: Option<u64>,
    },
    /// Account rate-limit *status* (distinct from the utilization windows above,
    /// which Claude only sends near a limit). `warning` is a human message when a
    /// window crosses its warning threshold (`status: allowed_warning`), else
    /// `None` (which clears a prior warning). `out_of_credits` reflects the
    /// monthly overage being disabled for lack of credits. Latest-wins.
    RateLimitStatus {
        warning: Option<String>,
        out_of_credits: Option<bool>,
    },
    /// One API request against the session's prompt cache, for its warmth
    /// (see `session::prompt_cache`). `at_ms` is when it ran when the source
    /// records it (a rollout row), else `None` for "now" (a live frame).
    /// `ttl_seconds` is the cache lifetime it bought, when the wire says.
    ApiRequest {
        at_ms: Option<i64>,
        message_id: Option<String>,
        ttl_seconds: Option<u64>,
        context_tokens: u64,
        model: Option<String>,
    },
    /// Session capabilities parsed from the stream `init` frame (fast mode,
    /// output style, MCP/skill/plugin/agent/memory counts). Set once per session.
    Capabilities(Capabilities),
    /// Claude's command catalog: the `commands` list of its `initialize`
    /// response or a `system/commands_changed` frame (raw; see
    /// [`crate::session::slash_commands::claude_catalog`]). Latest wins. The
    /// only place an MCP prompt's description arrives, and the only command
    /// list before the first turn's init frame.
    CommandCatalog(serde_json::Value),
    /// The reasoning-effort level now in force, as *confirmed by the provider*
    /// (Codex's `thread/settings/updated`). Latest-wins, and the only trustworthy
    /// effort signal there is: it also catches a change made in the provider's
    /// own TUI, which no request of ours would tell us about. Claude reports no
    /// equivalent — see the composer's optimistic path.
    Effort(String),
    /// A session-level error message.
    Error(String),
    /// The agent's current plan / checklist (Codex's `update_plan` / todo list).
    /// Last-write-wins full replacement — carried into the conversation store as
    /// a `plan` item by `apply_updates` (via `SessionStore::set_plan`), never as
    /// a `conversation_item`.
    Plan(Plan),
    /// Managed-provider subagent row update.
    Subagent(SubagentUpdate),
}

/// Parse a Codex `RateLimitSnapshot` — camelCase on the app-server wire
/// (`usedPercent`/`windowDurationMins`/`resetsAt`), snake_case in rollout
/// `event_msg`s (`used_percent`/`window_minutes`/`resets_at`) — into a
/// [`AgentUpdate::RateLimits`]. Each window is bucketed by its duration (≤12h →
/// the 5h slot, longer → the 7d slot), falling back to primary→5h /
/// secondary→7d when the duration is absent.
/// Open ANOTHER tool's SQLite database for reading — Codex's `state_5.sqlite`,
/// Copilot's `session-store.db`. Never ours; `store::Db` owns that one.
///
/// Read-only and WAL-aware FIRST, `immutable=1` only as a fallback, and the
/// order is load-bearing rather than a preference. `immutable=1` tells SQLite
/// to ignore the write-ahead log entirely, which is attractive (no locking, no
/// contention with the running CLI) and quietly catastrophic: measured
/// 2026-08-28, an immutable read of Copilot's `session-store.db` returned
/// **zero** `assistant_usage_events` rows while a WAL-aware read of the same
/// file returned all 56 — its 167 KB main file had last checkpointed two days
/// earlier and every event lived in a 3.3 MB uncheckpointed WAL. A UI shown
/// that zero would have reported "you have used nothing", which is the exact
/// class of lie this whole data layer exists to stop.
///
/// So: take the WAL. Concurrent readers are what WAL mode is for and they do
/// not block the writing CLI. The immutable fallback stays for the case that
/// genuinely needs it — a database on a read-only mount, where the `-shm` file
/// cannot be created — and a caller that gets it should treat missing rows as
/// unknown rather than as zero.
pub(crate) fn open_foreign_sqlite_readonly(path: &std::path::Path) -> Option<rusqlite::Connection> {
    if !path.is_file() {
        return None;
    }
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI;
    let display = path.display();
    rusqlite::Connection::open_with_flags(format!("file:{display}?mode=ro"), flags)
        .or_else(|_| {
            rusqlite::Connection::open_with_flags(
                format!("file:{display}?mode=ro&immutable=1"),
                flags,
            )
        })
        .ok()
}

pub(crate) fn rate_limits_from(v: &Value) -> Option<AgentUpdate> {
    fn window(w: &Value) -> (Option<f64>, Option<i64>, Option<u64>) {
        let pick = |keys: [&str; 2]| keys.iter().find_map(|k| w.get(*k));
        (
            pick(["usedPercent", "used_percent"]).and_then(Value::as_f64),
            pick(["resetsAt", "resets_at"]).and_then(Value::as_i64),
            pick(["windowDurationMins", "window_minutes"]).and_then(Value::as_u64),
        )
    }
    type Slot = (Option<f64>, Option<i64>, Option<u64>);
    let mut five: Slot = (None, None, None);
    let mut seven: Slot = (None, None, None);
    for key in ["primary", "secondary"] {
        let Some(w) = v.get(key).filter(|w| !w.is_null()) else {
            continue;
        };
        let (pct, resets, mins) = window(w);
        if pct.is_none() && resets.is_none() {
            continue;
        }
        let is_seven_day = mins.map_or(key == "secondary", |m| m > 720);
        if is_seven_day {
            seven = (pct, resets, mins);
        } else {
            five = (pct, resets, mins);
        }
    }
    if five == (None, None, None) && seven == (None, None, None) {
        return None;
    }
    Some(AgentUpdate::RateLimits {
        five_hour_pct: five.0,
        five_hour_resets_at: five.1,
        // Codex's own `windowDurationMins`: a "5h slot" window can be any
        // length up to 12h, so pass the reported figure rather than assuming.
        five_hour_window_minutes: five.2,
        seven_day_pct: seven.0,
        seven_day_resets_at: seven.1,
        seven_day_window_minutes: seven.2,
        // Codex reports only primary/secondary windows; no monthly overage.
        monthly_pct: None,
        monthly_resets_at: None,
        monthly_window_minutes: None,
    })
}

/// Parse a plan / todo-list payload from a provider event into a [`Plan`].
///
/// Codex surfaces the agent's plan in a few near-identical shapes depending on
/// the channel: the `update_plan` tool's arguments (`{ plan: [{ step, status
/// }] }`), an app-server `todoList`/`plan` item, or a rollout equivalent. This
/// reads whichever list key is present (`plan` / `steps` / `items` / `todos`)
/// and maps each entry defensively: step text from `content` / `step` / `text`
/// / `title`; status from an explicit `status` string (via
/// [`PlanStatus::from_wire`]) or a boolean `completed` flag. Returns `None` when
/// no recognizable step list is present, so it's safe to probe any item.
pub(crate) fn plan_from_value(v: &Value) -> Option<Plan> {
    let steps: Vec<PlanStep> = ["plan", "steps", "items", "todos"]
        .iter()
        .find_map(|k| v.get(*k).and_then(Value::as_array))?
        .iter()
        .filter_map(plan_step_from_value)
        .collect();
    if steps.is_empty() {
        return None;
    }
    Some(Plan {
        steps,
        updated_at: None,
    })
}

fn plan_step_from_value(v: &Value) -> Option<PlanStep> {
    let content = ["content", "step", "text", "title"]
        .iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))?
        .to_string();
    let status = v
        .get("status")
        .and_then(Value::as_str)
        .map(PlanStatus::from_wire)
        .or_else(|| {
            v.get("completed").and_then(Value::as_bool).map(|done| {
                if done {
                    PlanStatus::Completed
                } else {
                    PlanStatus::Pending
                }
            })
        })
        .unwrap_or(PlanStatus::Pending);
    let active_form = ["activeForm", "active_form"]
        .iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))
        .map(str::to_owned);
    Some(PlanStep {
        content,
        status,
        active_form,
    })
}

/// Context window size (tokens) for well-known model families, used when the
/// provider's own events don't report one. `None` for a model no row covers,
/// and the context meter simply doesn't render — a missing meter beats a wrong
/// one.
///
/// The KNOWLEDGE moved out from under this function: the hand-rolled
/// `if m.contains(...)` chain that used to live here was one of five parallel
/// window tables in this repo, and it disagreed with two of the others about
/// `gpt-5-codex`. It is now a call into [`crate::session::windows`], which is
/// pinned to contracts/model-context-windows.json alongside its TypeScript and
/// Go twins. The function survives because the call sites do.
pub fn context_window_for(model: &str) -> Option<u64> {
    crate::session::windows::window_for(model)
}

/// Window implied by a model string the session was *asked* for — the alias the
/// user picked (`opus[1m]`), not a concrete provider id. Claude Code strips the
/// `[1m]` marker from the `model` it writes into the transcript, so the request
/// is the only carrier of a 1M choice until the provider reports a window.
///
/// Deliberately narrower than [`context_window_for`]: it answers only "was 1M
/// asked for", and `None` means "says nothing", NOT "200k".
pub fn requested_context_window_for(model: &str) -> Option<u64> {
    crate::session::windows::requested_window_for(model)
}

/// Map an `AgentUpdate` to a conversation item, when it represents one.
/// What a batch of updates does to the row's compaction state.
#[derive(Debug, Clone, Copy)]
enum Compaction {
    /// Set or clear `compacting` only.
    Flag(bool),
    /// A boundary landed: clear `compacting`, count it, stamp the time.
    Boundary,
}

fn now_rfc3339() -> Option<String> {
    OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .ok()
}

pub fn conversation_item(update: &AgentUpdate) -> Option<ConversationItem> {
    // Managed adapters have no transcript rows to inherit timestamps from, so
    // stamp arrival time. Clients derive tool durations from the gap between a
    // tool_use and its tool_result — without stamps everything reads 0s.
    let now = OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .ok();
    match update {
        AgentUpdate::AssistantText(text) => Some(ConversationItem::AssistantText {
            text: text.clone(),
            timestamp: now,
        }),
        AgentUpdate::AssistantQuestions {
            text,
            questions,
            item_id,
        } => Some(ConversationItem::AssistantQuestions {
            text: text.clone(),
            questions: questions.clone(),
            is_async: true,
            item_id: item_id.clone(),
            timestamp: now,
        }),
        AgentUpdate::Notice(text) => Some(ConversationItem::AssistantNotice {
            text: text.clone(),
            notice: true,
            timestamp: now,
        }),
        AgentUpdate::UserText(text) => Some(ConversationItem::UserMessage {
            text: text.clone(),
            uuid: None,
            timestamp: now,
        }),
        AgentUpdate::ToolUse { id, name, input } => Some(ConversationItem::ToolUse {
            id: id.clone(),
            name: name.clone(),
            input: input.clone(),
            timestamp: now,
        }),
        AgentUpdate::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => Some(ConversationItem::ToolResult {
            tool_use_id: tool_use_id.clone(),
            content: content.clone(),
            is_error: *is_error,
            timestamp: now,
        }),
        _ => None,
    }
}

/// One rolling account window as a provider reported it. Every field is
/// optional on purpose: providers report different subsets, and "not reported"
/// has to stay distinguishable from zero all the way to the client.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct WindowReading {
    pub pct: Option<f64>,
    pub resets_at: Option<i64>,
    pub minutes: Option<u64>,
}

/// Running tally of model/usage/cost across a managed session, for the status
/// line. How input/output/cached_input/cost fold depends on what the provider's
/// wire figures mean, selected per-adapter via [`UsageAcc::additive`]:
///   - Default (max): the figures are session-CUMULATIVE running totals
///     (Claude, Codex), so the max is the latest total and the displayed
///     numbers never regress mid-turn.
///   - Additive (sum): the figures are PER-MESSAGE / per-step (OpenCode, Pi),
///     so summing them across the session gives the true totals — a max would
///     keep only the single biggest message and under-report.
///
/// Context occupancy (`context_tokens` / `context_window`) is the LATEST reading
/// in BOTH modes — never summed — because compaction legitimately shrinks it and
/// it feeds the context meter's occupancy, not a running total.
#[derive(Default)]
pub struct UsageAcc {
    model: Option<String>,
    input: Option<u64>,
    output: Option<u64>,
    cached_input: Option<u64>,
    cost: Option<f64>,
    context_tokens: Option<u64>,
    context_window: Option<u64>,
    /// Explicitly distinguishes "the provider has not reported a current
    /// request yet" from a real 0% reading. In particular, legacy Codex flat
    /// usage has a window beside cumulative billing totals but no active
    /// numerator.
    context_usage_state: Option<ContextUsageState>,
    /// Model that owned the last provider-reported context window. Copilot
    /// reports the window at `model.turn_started` and the prompt numerator at
    /// `model.model_call_success`; matching this owner lets that adjacent pair
    /// be correlated without ever falling back to the catalog.
    context_window_model: Option<String>,
    correlate_runtime_window_by_model: bool,
    /// Latest active-occupancy/effective-window pair received together, or from
    /// an explicitly enabled same-model runtime correlation. Unlike the display
    /// window, this is never filled from a model table and is therefore safe to
    /// publish as health evidence.
    context_health: Option<ContextHealth>,
    /// Whether the newest provider update addressed context health at all.
    /// This distinguishes an unrelated cost/rate tick from an explicit newer
    /// partial sample that must clear the previously published health pair.
    context_health_updated: bool,
    five_hour_pct: Option<f64>,
    five_hour_resets_at: Option<i64>,
    five_hour_window_minutes: Option<u64>,
    seven_day_pct: Option<f64>,
    seven_day_resets_at: Option<i64>,
    seven_day_window_minutes: Option<u64>,
    monthly_pct: Option<f64>,
    monthly_resets_at: Option<i64>,
    monthly_window_minutes: Option<u64>,
    rate_limit_warning: Option<String>,
    overage_out_of_credits: Option<bool>,
    capabilities: Option<Capabilities>,
    /// Claude's command catalog (see `AgentUpdate::CommandCatalog`): what
    /// describes the composer's commands, and lists them before init.
    command_catalog: Vec<crate::session::slash_commands::CatalogEntry>,
    /// The raw catalog `command_catalog` was parsed from, kept so a later
    /// init frame can re-resolve its MCP display names against the names
    /// init actually lists.
    command_catalog_raw: Option<serde_json::Value>,
    /// Provider-confirmed reasoning effort (see `AgentUpdate::Effort`).
    effort: Option<String>,
    /// Estimate cost from the pricing table when no native cost arrives.
    /// Opt-in per adapter: only sound where the wire's input/output totals are
    /// session-cumulative AND never carry dollars (Codex). Claude's stream
    /// totals are per-request maxes — an estimate there would flash a wrong
    /// figure before the first `result` event's real `total_cost_usd`.
    estimate_costs: bool,
    /// Sum input/output/cached_input/cost across `merge` calls instead of taking
    /// the max. Opt-in per adapter: only for providers whose wire figures are
    /// per-message / per-step (OpenCode, Pi) rather than session-cumulative.
    /// Never affects context occupancy, which stays latest-wins in both modes.
    additive: bool,
}

impl UsageAcc {
    pub fn new() -> Self {
        Self::default()
    }

    /// Pre-fill the model from spawn settings so the status line names it even
    /// before (or without) the provider's own usage events carrying one. A
    /// later event that does carry a model still overrides this.
    pub fn seed_model(&mut self, model: Option<&str>) {
        if self.model.is_none() {
            self.model = model.map(str::to_owned);
        }
    }

    /// Turn on pricing-table cost estimation (see the field's caveats).
    pub fn estimate_costs(&mut self) {
        self.estimate_costs = true;
    }

    /// Fold token/cost figures additively instead of by max (see the field's
    /// caveats). Use only for adapters whose wire figures are per-message.
    pub fn additive(&mut self) {
        self.additive = true;
    }

    /// Allow a per-call numerator to pair with the latest provider-reported
    /// window only when both name the same model. Copilot's captured wire splits
    /// those two facts across the start/success events of one model call.
    pub fn correlate_runtime_window_by_model(&mut self) {
        self.correlate_runtime_window_by_model = true;
    }
    #[allow(clippy::too_many_arguments)]
    fn merge(
        &mut self,
        model: Option<String>,
        input: Option<u64>,
        output: Option<u64>,
        cached_input: Option<u64>,
        cost: Option<f64>,
        context_tokens: Option<u64>,
        context_window: Option<u64>,
    ) {
        // Keep the identity carried by THIS observation separate from the
        // accumulator's display model. A seeded/previous model is useful for a
        // label but cannot prove that two split Copilot events belong together.
        let observation_model = model.clone();
        if model.is_some() {
            self.model = model;
        }
        // Per-message adapters (additive) SUM these across the session; cumulative
        // adapters MAX so the latest running total wins and never regresses.
        if let Some(i) = input {
            self.input = Some(match self.input {
                Some(c) if self.additive => c + i,
                Some(c) => c.max(i),
                None => i,
            });
        }
        if let Some(o) = output {
            self.output = Some(match self.output {
                Some(c) if self.additive => c + o,
                Some(c) => c.max(o),
                None => o,
            });
        }
        if let Some(ci) = cached_input {
            self.cached_input = Some(match self.cached_input {
                Some(c) if self.additive => c + ci,
                Some(c) => c.max(ci),
                None => ci,
            });
        }
        if let Some(c) = cost {
            self.cost = Some(match self.cost {
                Some(p) if self.additive => p + c,
                Some(p) => p.max(c),
                None => c,
            });
        }
        // context_tokens / context_window stay latest-wins in BOTH modes — never
        // summed (see the type doc): they feed occupancy, and compaction shrinks it.
        let model_owners_match = self
            .context_window_model
            .as_deref()
            .zip(observation_model.as_deref())
            .is_some_and(|(window_model, usage_model)| window_model == usage_model);
        let health_window = context_window.or_else(|| {
            (self.correlate_runtime_window_by_model
                && context_tokens.is_some()
                && model_owners_match)
                .then_some(self.context_window)
                .flatten()
        });
        if context_tokens.is_some() || context_window.is_some() {
            self.context_health_updated = true;
            self.context_health = match (context_tokens, health_window) {
                (Some(used), Some(window)) if window > 0 && used <= window => Some(ContextHealth {
                    used_tokens: used,
                    window_tokens: window,
                    used_pct: used as f64 / window as f64 * 100.0,
                    window_source: "runtime".to_string(),
                    observed_at: OffsetDateTime::now_utc(),
                    epoch: 0,
                    // Unstamped: the store stamps the session's provider.
                    provider: crate::session::state::Provider::Unknown(String::new()),
                }),
                // A newer partial/invalid occupancy update makes the prior
                // correlated pair no longer current. Wait for the next full
                // provider pair instead of retaining apparently fresh health.
                _ => None,
            };
        }
        let context_tokens_displayable = !self.correlate_runtime_window_by_model
            || context_window.is_some()
            || model_owners_match;
        if context_tokens.is_some() && context_tokens_displayable {
            self.context_tokens = context_tokens; // latest, not max — compaction shrinks it
            self.context_usage_state = None;
        } else if context_window.is_some()
            || (context_tokens.is_some() && self.correlate_runtime_window_by_model)
        {
            // A window-only tick cannot keep an older request's numerator. The
            // common case is a legacy Codex flat frame: its input counter is
            // cumulative billing, not active occupancy. A split Copilot usage
            // event with no explicit matching model is equally unproven.
            self.context_tokens = None;
            self.context_usage_state = Some(ContextUsageState::WaitingForRuntimeUsage);
        }
        if context_window.is_some() {
            self.context_window = context_window;
            self.context_window_model = observation_model;
        }
    }

    /// Fold in a rate-limit reading — latest wins per field (they only move
    /// forward between readings; a lower % just means the window rolled).
    /// Field-wise, because the wire doesn't always pair them: Claude's
    /// `rate_limit_event` can carry `resetsAt` without `utilization`, and that
    /// reading must still land instead of being dropped.
    /// A window's length folds the same way.
    fn merge_rate_limits(
        &mut self,
        five: WindowReading,
        seven: WindowReading,
        monthly: WindowReading,
    ) {
        fn take<T: Copy>(dst: &mut Option<T>, src: Option<T>) {
            if src.is_some() {
                *dst = src;
            }
        }
        take(&mut self.five_hour_pct, five.pct);
        take(&mut self.five_hour_resets_at, five.resets_at);
        take(&mut self.five_hour_window_minutes, five.minutes);
        take(&mut self.seven_day_pct, seven.pct);
        take(&mut self.seven_day_resets_at, seven.resets_at);
        take(&mut self.seven_day_window_minutes, seven.minutes);
        take(&mut self.monthly_pct, monthly.pct);
        take(&mut self.monthly_resets_at, monthly.resets_at);
        take(&mut self.monthly_window_minutes, monthly.minutes);
    }

    /// Fold in a rate-limit *status* reading. Both fields are latest-wins,
    /// including clearing a warning back to `None` when a later event reports the
    /// window is comfortable again.
    fn merge_rate_limit_status(&mut self, warning: Option<String>, out_of_credits: Option<bool>) {
        self.rate_limit_warning = warning;
        if out_of_credits.is_some() {
            self.overage_out_of_credits = out_of_credits;
        }
    }

    /// Build the `StatusLine` for `SessionStore::apply_status_line` — the same
    /// shape Claude's own statusLine feeds, so the renderer's bottom bar (model
    /// · context meter · tokens · cost) renders identically for every provider.
    /// The context %, previously Claude-only, is computed from the latest
    /// context occupancy over the provider-reported window (falling back to
    /// [`context_window_for`] by model id).
    fn build_status_line(&self, context_health_updated: bool) -> StatusLine {
        let window = self
            .context_window
            .or_else(|| self.model.as_deref().and_then(context_window_for));
        let pct = match (self.context_tokens, window) {
            (Some(ctx), Some(win)) if win > 0 => {
                Some(((ctx as f64 / win as f64) * 100.0).min(100.0))
            }
            _ => None,
        };
        // No native cost (Codex — OpenAI's wire carries no dollars): estimate
        // from the cumulative token totals and the pricing table. Unknown
        // models stay blank rather than invent a figure.
        let cost = self.cost.or_else(|| {
            self.estimate_costs
                .then(|| {
                    crate::session::pricing::estimate_cost(
                        self.model.as_deref(),
                        self.input,
                        self.cached_input,
                        self.output,
                    )
                })
                .flatten()
        });
        // Providers that never send an explicit warning (Codex) still get one
        // synthesized from the utilization windows they do report.
        let warning = self.rate_limit_warning.clone().or_else(|| {
            synthesized_rate_limit_warning(&[
                ("5-hour", self.five_hour_pct),
                ("7-day", self.seven_day_pct),
                ("monthly", self.monthly_pct),
            ])
        });
        StatusLine {
            model_display: self.model.clone(),
            context_used_pct: pct,
            context_window_size: window,
            context_usage_state: self.context_usage_state,
            context_health: self.context_health.clone(),
            context_health_updated,
            total_input_tokens: self.input,
            total_output_tokens: self.output,
            cached_input_tokens: self.cached_input,
            cost_usd: cost,
            five_hour_pct: self.five_hour_pct,
            five_hour_resets_at: self.five_hour_resets_at,
            five_hour_window_minutes: self.five_hour_window_minutes,
            seven_day_pct: self.seven_day_pct,
            seven_day_resets_at: self.seven_day_resets_at,
            seven_day_window_minutes: self.seven_day_window_minutes,
            monthly_pct: self.monthly_pct,
            monthly_resets_at: self.monthly_resets_at,
            monthly_window_minutes: self.monthly_window_minutes,
            rate_limit_warning: warning,
            overage_out_of_credits: self.overage_out_of_credits,
            capabilities: self.capabilities.clone(),
            effort: self.effort.clone(),
            received_at: Some(OffsetDateTime::now_utc()),
        }
    }

    #[cfg(test)]
    fn status_line(&self) -> StatusLine {
        self.build_status_line(false)
    }

    /// Build the next line for SessionStore, consuming the explicit context
    /// update marker so later unrelated ticks retain (rather than repeatedly
    /// clear) whichever health sample the store accepted.
    fn take_status_line(&mut self) -> StatusLine {
        let updated = std::mem::take(&mut self.context_health_updated);
        self.build_status_line(updated)
    }
}

/// "You're close to your … usage limit — NN% used" once a window crosses 80%,
/// mirroring the phrasing Claude's own `rate_limit_event` warning uses so the
/// banner reads identically for every provider. Highest window wins. Clears
/// (returns `None`) once every window is back under the threshold.
fn synthesized_rate_limit_warning(windows: &[(&str, Option<f64>)]) -> Option<String> {
    const THRESHOLD: f64 = 80.0;
    windows
        .iter()
        .filter_map(|(label, pct)| pct.map(|p| (*label, p)))
        .filter(|(_, p)| *p >= THRESHOLD)
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(label, p)| format!("You're close to your {label} usage limit — {p:.0}% used"))
}

/// Write a managed session's mode through the store's guarded funnel and sync
/// the driver's own `cur_mode` mirror to what the store actually holds.
///
/// Every adapter keeps a local `cur_mode` because it drives decisions the store
/// can't (which frame re-surfaces a queued approval, whether to bother writing
/// at all). That mirror is only safe if it follows the store rather than the
/// request: a [`PendingWrite::Keep`] write is suppressed while an approval or
/// question is parked, and a driver that then believed its own `Responding`
/// would go on to make every later decision on a mode the store never adopted.
///
/// An unregistered session (teardown race) has no state to read back, so the
/// mirror takes the requested mode — the same thing the pre-funnel code did.
pub(crate) fn set_mode(
    store: &SessionStore,
    session_id: &str,
    mode: SessionMode,
    write: PendingWrite,
    cur_mode: &mut SessionMode,
) {
    *cur_mode = match store.set_managed_mode(session_id, mode, write) {
        Some(state) => state.mode,
        None => mode,
    };
}

/// Mode bookkeeping for a user message that was just written to an agent's
/// stdin. Shared by every managed driver's send arm (claude stream, codex,
/// opencode, pi) — each had its own copy, and three of the four had the copy
/// aae765a3 had to fix.
///
/// A parked approval/question is a PAUSE: the CLI is blocked on the user, not
/// working. Reasserting `Responding` here must never demote it —
/// `set_managed_mode` would also drop the `pending` card (a `Responding` write
/// carries none), leaving a session that reports `responding` (clients:
/// "streaming") while the CLI is still blocked on an unanswered
/// `can_use_tool`, with no approval record left to answer. The parked request
/// only lives inside this driver, so nothing else can repair it: the session
/// wedges silently and its transcript stops growing.
///
/// This is the same invariant as `apply_updates`' `Busy` arm and the
/// `background_tasks_changed` paths in `handle_line`: a parked request may only
/// be written by the feed that raised it, and enrichment may not touch it at
/// all. It is no longer re-derived here — the write goes in as
/// [`PendingWrite::Keep`], which carries no owner precisely because it may
/// never touch the slot whoever sends it, and the store is what refuses it.
/// Only the state write is suppressed: the message itself already went down
/// stdin and still queues in the CLI.
///
/// Note "one feed" is not the same as "one request": on codex, opencode and pi
/// the `AskUserQuestion` MCP shim (`daemon::mcp_ask`) can have a question
/// blocking the agent at the same time as this driver has an approval, and the
/// store keeps both (see [`PendingOwner`]). A driver must therefore take its
/// `cur_mode` from what `set_managed_mode` returns, never from what it asked
/// for — releasing its own card can legitimately leave the session parked on
/// the other feed's.
pub(crate) fn note_user_send(store: &SessionStore, session_id: &str, cur_mode: &mut SessionMode) {
    if *cur_mode != SessionMode::Responding {
        set_mode(
            store,
            session_id,
            SessionMode::Responding,
            PendingWrite::Keep,
            cur_mode,
        );
    }
}

/// Drive the stores from a batch of translated updates. Shared by every
/// adapter. Mode changes are debounced (Approval always re-applies since its
/// `pending` can change); conversation items are pushed together; usage
/// refreshes the status line.
pub fn apply_updates(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    updates: Vec<AgentUpdate>,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
) {
    if let Some(scope) = &store.execution_scope {
        scope.collect(session_id, None, || {
            apply_updates_current(store, conv, session_id, updates, cur_mode, acc)
        });
    } else {
        apply_updates_current(store, conv, session_id, updates, cur_mode, acc);
    }
}

fn apply_updates_current(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    updates: Vec<AgentUpdate>,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
) {
    let mut items = Vec::new();
    // The mode this batch resolves to, paired with what it means to do to the
    // session's single pending slot. Carrying the intent (rather than a bare
    // `Option<Pending>`) is what lets the store refuse a liveness write that
    // would clobber a parked request — see [`PendingWrite`].
    let mut new_mode: Option<(SessionMode, PendingWrite)> = None;
    let mut usage_changed = false;
    // Latest plan in this batch (last-write-wins); applied after the item push
    // so its own conversation item lands just past the batch's items.
    let mut plan: Option<Plan> = None;
    let mut subagents = Vec::new();
    // The batch's last compaction fact; a boundary implies "finished".
    let mut compaction: Option<Compaction> = None;

    for update in &updates {
        match update {
            // A genuine turn end (a `result` frame) really is the CLI saying
            // the turn is over, so it is allowed to clear a parked request —
            // unlike `Busy`, which is only a liveness ping.
            AgentUpdate::Idle => {
                new_mode = Some((
                    SessionMode::Input,
                    PendingWrite::Resolve(PendingOwner::Primary),
                ));
                // A turn end is also the end of any compaction in it: an
                // interrupted or failed compaction sends no closing status,
                // and a `compacting` left up holds the message queue forever.
                if compaction.is_none() {
                    compaction = Some(Compaction::Flag(false));
                }
            }
            AgentUpdate::Busy => {
                // A parked approval/question is a PAUSE: the agent is blocked
                // on the user, not working. `Busy` is a liveness ping and says
                // nothing about that, so it goes in as `Keep` and the store
                // drops it while a request is parked. Left unguarded (as it
                // was) it demoted the pause to `Responding` AND dropped the
                // card, leaving a session that reports "streaming" while the
                // CLI is still blocked on an unanswered `can_use_tool` with no
                // approval record to answer — unrepairable from outside,
                // because the daemon is the only holder of the parked request.
                //
                // The `new_mode.is_none()` check is a different thing and
                // stays: within one batch, an explicit `Idle`/`Approval`
                // outranks a liveness ping.
                if new_mode.is_none() {
                    new_mode = Some((SessionMode::Responding, PendingWrite::Keep));
                }
            }
            AgentUpdate::PermissionPending {
                tool, summary, raw, ..
            } => {
                // NOTE: surfacing the pending approval is accurate telemetry, but
                // forwarding the user's decision back to the provider's approval
                // API is a follow-up (Phase 4).
                new_mode = Some((
                    SessionMode::Approval,
                    PendingWrite::Park(
                        PendingOwner::Primary,
                        Pending::Approval {
                            tool: tool.clone(),
                            summary: summary.clone(),
                            raw: raw.clone(),
                        },
                    ),
                ));
            }
            AgentUpdate::Usage {
                model,
                input_tokens,
                output_tokens,
                cached_input_tokens,
                cost_usd,
                context_tokens,
                context_window,
            } => {
                acc.merge(
                    model.clone(),
                    *input_tokens,
                    *output_tokens,
                    *cached_input_tokens,
                    *cost_usd,
                    *context_tokens,
                    *context_window,
                );
                usage_changed = true;
            }
            AgentUpdate::RateLimits {
                five_hour_pct,
                five_hour_resets_at,
                five_hour_window_minutes,
                seven_day_pct,
                seven_day_resets_at,
                seven_day_window_minutes,
                monthly_pct,
                monthly_resets_at,
                monthly_window_minutes,
            } => {
                acc.merge_rate_limits(
                    WindowReading {
                        pct: *five_hour_pct,
                        resets_at: *five_hour_resets_at,
                        minutes: *five_hour_window_minutes,
                    },
                    WindowReading {
                        pct: *seven_day_pct,
                        resets_at: *seven_day_resets_at,
                        minutes: *seven_day_window_minutes,
                    },
                    WindowReading {
                        pct: *monthly_pct,
                        resets_at: *monthly_resets_at,
                        minutes: *monthly_window_minutes,
                    },
                );
                usage_changed = true;
            }
            AgentUpdate::RateLimitStatus {
                warning,
                out_of_credits,
            } => {
                acc.merge_rate_limit_status(warning.clone(), *out_of_credits);
                usage_changed = true;
            }
            AgentUpdate::ApiRequest {
                at_ms,
                message_id,
                ttl_seconds,
                context_tokens,
                model,
            } => store.note_api_request(
                session_id,
                crate::session::prompt_cache::RequestObservation {
                    at_ms: at_ms.unwrap_or_else(crate::session::prompt_cache::now_ms),
                    message_id: message_id.clone(),
                    ttl_seconds: *ttl_seconds,
                    context_tokens: *context_tokens,
                    model: model.clone(),
                },
            ),
            AgentUpdate::Capabilities(caps) => {
                // The catalog may have arrived first and guessed between the
                // readings of a colon-holding MCP name; init's list decides.
                if let (Some(raw), Some(inventory)) =
                    (acc.command_catalog_raw.as_ref(), caps.inventory.as_ref())
                {
                    acc.command_catalog = crate::session::slash_commands::claude_catalog(
                        raw,
                        &inventory.slash_commands,
                    );
                }
                store.set_slash_commands(
                    session_id,
                    crate::session::slash_commands::from_claude_inventory(
                        caps.inventory.as_ref(),
                        &acc.command_catalog,
                    ),
                );
                acc.capabilities = Some(caps.clone());
                usage_changed = true;
            }
            AgentUpdate::CommandCatalog(commands) => {
                let inventory = acc.capabilities.as_ref().and_then(|c| c.inventory.as_ref());
                let known = inventory.map_or(&[][..], |i| i.slash_commands.as_slice());
                acc.command_catalog =
                    crate::session::slash_commands::claude_catalog(commands, known);
                acc.command_catalog_raw = Some(commands.clone());
                store.set_slash_commands(
                    session_id,
                    crate::session::slash_commands::from_claude_inventory(
                        inventory,
                        &acc.command_catalog,
                    ),
                );
            }
            AgentUpdate::Effort(level) => {
                acc.effort = Some(level.clone());
                usage_changed = true;
            }
            AgentUpdate::Error(msg) => {
                // A managed provider (Codex/OpenCode/Pi) reported an agent-side
                // failure. Log it and surface it in the conversation so the GUI
                // shows it instead of silently swallowing it. The renderer only
                // renders known item kinds, so ride it in as assistant text with
                // a clear marker rather than a bespoke variant it would drop.
                tracing::warn!(session = %session_id, error = %msg, "managed session error");
                // The trailing newline is load-bearing, not cosmetic: the
                // conversation store COALESCES consecutive assistant_text
                // items, so an error followed by the turn's real reply ran
                // straight into it — "…no structured questions).OK" was the
                // live shape on a copilot session whose facade failed to
                // attach. `errorMarkerReason` (the wake path) reads only the
                // first line, so it is unaffected either way.
                items.push(ConversationItem::AssistantText {
                    text: format!("⚠️ Error: {msg}\n"),
                    timestamp: None,
                });
            }
            AgentUpdate::Plan(p) => plan = Some(p.clone()),
            AgentUpdate::Subagent(update) => subagents.push(update.clone()),
            AgentUpdate::Reasoning {
                item_id,
                text,
                complete,
            } => {
                let streamed = *complete
                    && (items.iter().any(|i| {
                        matches!(i, ConversationItem::Reasoning { item_id: id, .. } if id == item_id)
                    }) || conv.has_reasoning(session_id, item_id));
                if !text.is_empty() && !streamed {
                    // Fragments of one block in one batch are one item.
                    match items.last_mut() {
                        Some(ConversationItem::Reasoning {
                            item_id: prev,
                            text: so_far,
                            ..
                        }) if prev == item_id => so_far.push_str(text),
                        _ => items.push(ConversationItem::Reasoning {
                            item_id: item_id.clone(),
                            text: text.clone(),
                            timestamp: now_rfc3339(),
                        }),
                    }
                }
            }
            AgentUpdate::Compacting(on) => {
                // A finish never undoes this batch's boundary (which already
                // means finished, and also counts the compaction).
                if !(matches!(compaction, Some(Compaction::Boundary)) && !*on) {
                    compaction = Some(Compaction::Flag(*on));
                }
            }
            AgentUpdate::Compacted {
                trigger,
                pre_tokens,
                post_tokens,
                legacy,
            } => {
                let duplicate = *legacy
                    && (items
                        .iter()
                        .any(|i| matches!(i, ConversationItem::Compaction { .. }))
                        || conv.compacted_this_turn(session_id));
                if !duplicate {
                    items.push(ConversationItem::Compaction {
                        trigger: trigger.clone(),
                        pre_tokens: *pre_tokens,
                        post_tokens: *post_tokens,
                        timestamp: now_rfc3339(),
                    });
                    compaction = Some(Compaction::Boundary);
                }
            }
            AgentUpdate::AssistantText(_)
            | AgentUpdate::AssistantQuestions { .. }
            | AgentUpdate::Notice(_)
            | AgentUpdate::UserText(_)
            | AgentUpdate::ToolUse { .. }
            | AgentUpdate::ToolResult { .. } => {
                if let Some(item) = conversation_item(update) {
                    items.push(item);
                }
            }
        }
    }

    if !items.is_empty() {
        conv.push(session_id, items);
    }
    match compaction {
        Some(Compaction::Flag(on)) => store.set_compacting(session_id, on),
        Some(Compaction::Boundary) => store.note_compaction(session_id),
        None => {}
    }
    if let Some(plan) = plan {
        store.set_plan(conv, session_id, plan);
    }
    for subagent in subagents {
        store.apply_subagent_update(session_id, subagent);
    }
    if let Some((mode, write)) = new_mode {
        // Approval always re-applies: its `pending` payload can change even
        // when the mode doesn't (a second parked request replacing the card).
        if mode != *cur_mode || mode == SessionMode::Approval {
            set_mode(store, session_id, mode, write, cur_mode);
        }
    }
    if usage_changed {
        store.apply_status_line(session_id, acc.take_status_line());
    }
}
/// The profile half of a managed spawn: the harness's config-root environment
/// and the extra argv that go with it.
///
/// One type for every harness because it IS one primitive wearing three names.
/// `CLAUDE_CONFIG_DIR`, `CODEX_HOME` and `COPILOT_HOME` all say "read your
/// config from here", and `codex -p <preset>` rides the same argv channel as
/// Claude's `--settings`. The caller (the hub's profile store) resolves which
/// name applies and sends the resolved pair; the daemon does not need to know which harness it is
/// looking at in order to pass it on.
///
/// It exists because passing it on is exactly what the daemon was NOT doing.
/// `/sessions/spawn-managed` forwarded `env`/`extra_args` into the claude_stream
/// arm only, so a Codex or Copilot profile changed the Settings form, the spawn
/// picker and the payload on the wire — and nothing about the process that
/// actually ran. Threading one value through every arm is what makes a dropped
/// field a compile error instead of a silent no-op.
#[derive(Debug, Clone, Default)]
pub struct SpawnExtras {
    /// Merged on top of the daemon's own environment, never replacing it.
    pub env: HashMap<String, String>,
    /// Appended verbatim after the argv the daemon builds.
    pub extra_args: Vec<String>,
    /// Extra skill directories for this session only (Workspacer's role
    /// skills). Codex applies them to the session's own app-server with
    /// `skills/extraRoots/set`; adapters without a per-session skills channel
    /// ignore them (the launcher's instruction line names the files instead).
    pub skill_roots: Vec<String>,
    /// Codex only: the `codex.experimentalApi` opt-in. Sends
    /// `capabilities.experimentalApi` on `initialize` and enables the
    /// experimental extras (background-terminal stop/list, plan mode).
    pub codex_experimental: bool,
}

/// Spawn a PTY child and wire it into an already-registered session's byte
/// stream + input channel — the **Term half** of a hybrid managed agent. Output
/// is pumped through `record_output` (onto the session's byte broadcast); input
/// arrives via the `WrapperHandle` registered with `attach_pty`. Returns the
/// handle so the caller can kill the child when the session ends.
///
/// Shared by the hybrid adapters (OpenCode `attach`, Codex `resume --remote`):
/// each drives a structured GUI from its own machine interface *and* runs the
/// agent's native TUI in a PTY attached to the same live session, so the GUI and
/// Term are two views of one conversation.
pub(crate) fn spawn_attach_pty(
    store: &SessionStore,
    session_id: &str,
    argv: &[String],
    cwd: &str,
    env: &HashMap<String, String>,
) -> anyhow::Result<Arc<pty::PtyHandle>> {
    spawn_attach_pty_owned(store, session_id, argv, cwd, env, None)
}

/// Codex calls this inside its registration transaction. The token also guards
/// the delayed output pump; other adapters keep the original unowned path.
pub(crate) fn spawn_attach_pty_owned(
    store: &SessionStore,
    session_id: &str,
    argv: &[String],
    cwd: &str,
    env: &HashMap<String, String>,
    generation: Option<u64>,
) -> anyhow::Result<Arc<pty::PtyHandle>> {
    let handle = Arc::new(pty::spawn(
        argv,
        cwd,
        PtySize {
            cols: 120,
            rows: 32,
            pixel_width: 0,
            pixel_height: 0,
        },
        env,
    )?);

    // input pump: WrapperMessage (from POST /sessions/:id/input) -> PTY
    let (input_tx, mut input_rx) = mpsc::unbounded_channel::<WrapperMessage>();
    let pty_in = handle.clone();
    tokio::spawn(async move {
        while let Some(msg) = input_rx.recv().await {
            match msg {
                WrapperMessage::Input { bytes } => {
                    if let Ok(decoded) = B64.decode(bytes.as_bytes()) {
                        let _ = pty::write_bytes(&pty_in, &decoded).await;
                    }
                }
                WrapperMessage::Signal { signal } => match signal {
                    Signal::Sigint => {
                        let _ = pty::write_bytes(&pty_in, b"\x03").await;
                    }
                    other => {
                        let _ = pty::signal_child(&pty_in, other);
                    }
                },
                WrapperMessage::Resize { cols, rows } => {
                    let _ = pty::resize(&pty_in, cols, rows).await;
                }
                _ => {}
            }
        }
    });

    // output pump: PTY -> record_output -> byte broadcast (the Term view)
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    pty::start_reader(&handle, out_tx)?;
    let store_out = store.clone();
    let sid = session_id.to_string();
    let handle_for_reader = handle.clone();
    tokio::spawn(async move {
        while let Some(chunk) = out_rx.recv().await {
            match generation {
                Some(generation) => {
                    store_out
                        .record_output_owned(&sid, &chunk, generation)
                        .await
                }
                None => store_out.record_output(&sid, &chunk).await,
            }
        }
        // TUI exited (reader EOF) — reap it so it isn't left a zombie, but only
        // clear the registry slot if it still holds *this* TUI: a restart on the
        // same session id may already have attached its own.
        store_out.reap_pty_owned(&sid, &handle_for_reader);
    });

    // Register the TUI child so daemon shutdown kills it too (it's a portable-pty
    // child with no kill-on-drop, like the in-daemon PTY path).
    store.register_pty(session_id, handle.clone());
    store.attach_pty(session_id, WrapperHandle { tx: input_tx });
    Ok(handle)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window's length is data, not a convention: a Codex primary window is
    /// bucketed into the 5h slot at anything up to 12h, so the slot's name says
    /// nothing about how long the window actually is. The reported figure has to
    /// ride through, or a 90-minute window gets labelled "5 hours" downstream.
    #[test]
    fn codex_windows_carry_their_reported_length() {
        let snap = serde_json::json!({
            "primary": { "usedPercent": 40.0, "windowDurationMins": 90, "resetsAt": 1783121345 },
            "secondary": { "usedPercent": 3.0, "windowDurationMins": 10080, "resetsAt": 1783708145 }
        });
        let AgentUpdate::RateLimits {
            five_hour_window_minutes,
            seven_day_window_minutes,
            monthly_window_minutes,
            monthly_pct,
            ..
        } = rate_limits_from(&snap).expect("windows parse")
        else {
            panic!("expected RateLimits");
        };
        assert_eq!(five_hour_window_minutes, Some(90));
        assert_eq!(seven_day_window_minutes, Some(10_080));
        // Codex has no monthly window at all. Nothing may be invented for it:
        // an absent window must stay absent rather than become a 0% meter.
        assert_eq!(monthly_pct, None);
        assert_eq!(monthly_window_minutes, None);
    }

    /// A window the provider reports without a duration keeps `None`, so the
    /// client falls back to the slot's own name instead of a guessed length.
    #[test]
    fn codex_window_without_a_duration_reports_none() {
        let snap = serde_json::json!({
            "primary": { "usedPercent": 12.0, "resetsAt": 1783121345 }
        });
        let AgentUpdate::RateLimits {
            five_hour_pct,
            five_hour_window_minutes,
            ..
        } = rate_limits_from(&snap).expect("windows parse")
        else {
            panic!("expected RateLimits");
        };
        assert_eq!(five_hour_pct, Some(12.0));
        assert_eq!(five_hour_window_minutes, None);
    }

    #[test]
    fn model_cache_ttl_and_stale_fallback() {
        let key = "test-provider:test-bin-abc123"; // unique: MODEL_CACHE is global
        let models = vec![ModelInfo {
            id: "m1".into(),
            label: "M1".into(),
            default: true,
            effort_levels: vec![],
            default_effort: None,
            default_context_window: None,
            max_context_window: None,
            effective_context_window_percent: None,
        }];

        // Fresh entry is served both as a fresh hit and as last-known-good.
        model_cache_put(key, &models);
        assert!(
            model_cache_get(key, Some(MODEL_CACHE_TTL)).is_some(),
            "fresh hit"
        );
        assert!(model_cache_get(key, None).is_some(), "any-age hit");

        // An entry older than the TTL is NOT a fresh hit, but IS still available
        // as the stale fallback (what we serve when a live query fails).
        if let Some(old) = std::time::Instant::now().checked_sub(MODEL_CACHE_TTL * 2) {
            MODEL_CACHE.lock().unwrap().insert(
                key.into(),
                ModelCacheEntry {
                    at: Some(old),
                    models,
                },
            );
            assert!(
                model_cache_get(key, Some(MODEL_CACHE_TTL)).is_none(),
                "stale is not a fresh hit"
            );
            assert!(
                model_cache_get(key, None).is_some(),
                "stale still served as last-known-good"
            );
        }

        // Unknown key → nothing cached.
        assert!(model_cache_get("test-provider:never-seen", None).is_none());
    }

    #[tokio::test]
    async fn a_stale_model_list_is_served_at_once_and_refreshed_behind() {
        let key = "test-provider:stale-while-refresh";
        let model = |id: &str| ModelInfo {
            id: id.into(),
            label: id.into(),
            default: false,
            effort_levels: Vec::new(),
            default_effort: None,
            default_context_window: None,
            max_context_window: None,
            effective_context_window_percent: None,
        };
        // A list read back from disk: known, but never fresh.
        MODEL_CACHE.lock().unwrap().insert(
            key.into(),
            ModelCacheEntry {
                at: None,
                models: vec![model("old")],
            },
        );
        let (release, gate) = tokio::sync::oneshot::channel::<()>();
        let (done, finished) = tokio::sync::oneshot::channel::<()>();
        let served = cached_or_refresh(key.into(), async move {
            let _ = gate.await;
            let _ = done.send(());
            Ok(vec![model("new")])
        })
        .await
        .unwrap();
        assert_eq!(
            served[0].id, "old",
            "the picker never waits on a known list"
        );
        release.send(()).unwrap();
        finished.await.unwrap();
        for _ in 0..100 {
            if model_cache_get(key, Some(MODEL_CACHE_TTL)).is_some_and(|m| m[0].id == "new") {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("the background refresh never landed");
    }

    #[tokio::test]
    async fn concurrent_model_cache_misses_share_success_and_failure() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        for succeeds in [true, false] {
            let calls = AtomicUsize::new(0);
            let key = format!("test-provider:concurrent-{succeeds}");
            let fetch = || async {
                calls.fetch_add(1, Ordering::SeqCst);
                // Both requests must enter the same in-flight group.
                tokio::task::yield_now().await;
                if succeeds {
                    Ok(Vec::new())
                } else {
                    anyhow::bail!("offline")
                }
            };
            let (a, b) = tokio::join!(
                cached_or_fetch(key.clone(), fetch()),
                cached_or_fetch(key.clone(), fetch())
            );
            assert_eq!(a.is_ok(), succeeds);
            assert_eq!(b.is_ok(), succeeds);
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            if !succeeds {
                assert!(
                    cached_or_fetch(key, async { Ok(Vec::new()) }).await.is_ok(),
                    "failure must not poison later retries"
                );
            }
        }
    }

    #[tokio::test]
    async fn cancelled_model_fetch_releases_waiters_and_other_keys_are_independent() {
        let key = "test-provider:cancelled-query".to_owned();
        let (started, ready) = tokio::sync::oneshot::channel();
        let first_key = key.clone();
        let first = tokio::spawn(async move {
            cached_or_fetch(first_key, async {
                let _ = started.send(());
                std::future::pending().await
            })
            .await
        });
        ready.await.unwrap();
        assert!(
            cached_or_fetch("test-provider:independent".into(), async { Ok(Vec::new()) })
                .await
                .is_ok()
        );
        first.abort();
        let _ = first.await;
        assert!(tokio::time::timeout(
            std::time::Duration::from_secs(1),
            cached_or_fetch(key, async { Ok(Vec::new()) })
        )
        .await
        .unwrap()
        .is_ok());
    }

    #[test]
    fn status_line_sets_only_known_fields() {
        let mut acc = UsageAcc::new();
        acc.merge(
            Some("m".into()),
            Some(10),
            Some(2),
            None,
            Some(0.5),
            None,
            None,
        );
        let sl = acc.status_line();
        assert_eq!(sl.model_display.as_deref(), Some("m"));
        assert_eq!(sl.total_input_tokens, Some(10));
        assert_eq!(sl.total_output_tokens, Some(2));
        assert_eq!(sl.cost_usd, Some(0.5));
        // Unknown model + no reported window → no context meter.
        assert!(sl.context_used_pct.is_none());
        assert!(sl.received_at.is_some());
    }

    #[test]
    fn status_line_estimates_cost_only_when_opted_in() {
        // Codex-shaped: cumulative tokens, no native cost, known model.
        // 2M input (1M cached) + 1M output on gpt-5-codex = 1.25 + 0.125 + 10.
        let mut acc = UsageAcc::new();
        acc.merge(
            Some("gpt-5-codex".into()),
            Some(2_000_000),
            Some(1_000_000),
            Some(1_000_000),
            None,
            None,
            None,
        );
        // Not opted in (Claude-style adapters) → no invented figure.
        assert!(acc.status_line().cost_usd.is_none());
        acc.estimate_costs();
        assert!((acc.status_line().cost_usd.unwrap() - 11.375).abs() < 1e-9);
        // A native cost, once it exists, always wins over the estimate.
        acc.merge(None, None, None, None, Some(2.0), None, None);
        assert_eq!(acc.status_line().cost_usd, Some(2.0));
    }

    #[test]
    fn status_line_synthesizes_rate_limit_warning_from_windows() {
        // Providers that never send an explicit warning (Codex) get one
        // synthesized once a window crosses 80% — highest window wins — and
        // it clears when the windows roll back under.
        let mut acc = UsageAcc::new();
        acc.merge_rate_limits(
            WindowReading {
                pct: Some(45.0),
                ..Default::default()
            },
            WindowReading {
                pct: Some(60.0),
                ..Default::default()
            },
            WindowReading::default(),
        );
        assert!(acc.status_line().rate_limit_warning.is_none());
        acc.merge_rate_limits(
            WindowReading {
                pct: Some(85.0),
                ..Default::default()
            },
            WindowReading {
                pct: Some(91.0),
                ..Default::default()
            },
            WindowReading::default(),
        );
        assert_eq!(
            acc.status_line().rate_limit_warning.as_deref(),
            Some("You're close to your 7-day usage limit — 91% used")
        );
        acc.merge_rate_limits(
            WindowReading {
                pct: Some(3.0),
                ..Default::default()
            },
            WindowReading {
                pct: Some(12.0),
                ..Default::default()
            },
            WindowReading::default(),
        );
        assert!(acc.status_line().rate_limit_warning.is_none());
        // An explicit provider warning always wins over the synthesized one.
        acc.merge_rate_limit_status(Some("explicit".into()), None);
        assert_eq!(
            acc.status_line().rate_limit_warning.as_deref(),
            Some("explicit")
        );
    }

    #[test]
    fn rate_limit_reading_without_utilization_still_lands() {
        // Claude's `rate_limit_event` can carry only `resetsAt` (no
        // `utilization`) — the reset time must reach the status line anyway,
        // and a later pct-only reading must not clobber it.
        let mut acc = UsageAcc::new();
        acc.merge_rate_limits(
            WindowReading {
                resets_at: Some(1_783_314_600),
                ..Default::default()
            },
            WindowReading::default(),
            WindowReading::default(),
        );
        acc.merge_rate_limits(
            WindowReading {
                pct: Some(19.0),
                ..Default::default()
            },
            WindowReading::default(),
            WindowReading::default(),
        );
        let sl = acc.status_line();
        assert_eq!(sl.five_hour_resets_at, Some(1_783_314_600));
        assert_eq!(sl.five_hour_pct, Some(19.0));
        assert!(sl.seven_day_pct.is_none());
    }

    #[test]
    fn monthly_overage_window_reaches_status_line() {
        // The `overage` window is a distinct bucket — it must not land in the
        // 5h/7d fields, and its reset time must survive a later pct-only read.
        let mut acc = UsageAcc::new();
        acc.merge_rate_limits(
            WindowReading::default(),
            WindowReading::default(),
            WindowReading {
                pct: Some(42.0),
                resets_at: Some(1_785_000_000),
                ..Default::default()
            },
        );
        acc.merge_rate_limits(
            WindowReading {
                pct: Some(19.0),
                ..Default::default()
            },
            WindowReading::default(),
            WindowReading::default(),
        );
        let sl = acc.status_line();
        assert_eq!(sl.monthly_pct, Some(42.0));
        assert_eq!(sl.monthly_resets_at, Some(1_785_000_000));
        assert_eq!(sl.five_hour_pct, Some(19.0));
    }

    #[test]
    fn status_line_computes_context_pct_from_reported_window() {
        let mut acc = UsageAcc::new();
        acc.merge(
            None,
            Some(10),
            Some(2),
            None,
            None,
            Some(50_000),
            Some(200_000),
        );
        let sl = acc.status_line();
        assert_eq!(sl.context_window_size, Some(200_000));
        assert!((sl.context_used_pct.unwrap() - 25.0).abs() < 0.001);
        let health = sl.context_health.expect("paired runtime sample");
        assert_eq!(health.used_tokens, 50_000);
        assert_eq!(health.window_tokens, 200_000);
        assert_eq!(health.window_source, "runtime");
    }

    #[test]
    fn status_line_falls_back_to_window_table_by_model() {
        let mut acc = UsageAcc::new();
        acc.merge(
            Some("anthropic/claude-sonnet-4-5".into()),
            None,
            None,
            None,
            None,
            Some(100_000),
            None,
        );
        let sl = acc.status_line();
        assert_eq!(sl.context_window_size, Some(200_000));
        assert!((sl.context_used_pct.unwrap() - 50.0).abs() < 0.001);
        assert!(
            sl.context_health.is_none(),
            "a model-table display fallback must never become health evidence"
        );
        // Context % is capped at 100 even if occupancy overshoots the window.
        acc.merge(None, None, None, None, None, Some(999_999), None);
        assert!((acc.status_line().context_used_pct.unwrap() - 100.0).abs() < 0.001);
    }

    #[test]
    fn an_incomplete_successor_sample_clears_prior_context_health() {
        let mut acc = UsageAcc::default();
        acc.merge(None, None, None, None, None, Some(50_000), Some(200_000));
        assert!(acc.status_line().context_health.is_some());

        acc.merge(None, None, None, None, None, Some(40_000), None);
        assert!(
            acc.status_line().context_health.is_none(),
            "the old denominator must not be paired with a newer numerator"
        );
    }

    #[test]
    fn partial_successor_invalidation_survives_usage_acc_and_session_store() {
        let store = SessionStore::new();
        store.register_managed("c1", "/tmp", "codex");
        let conv = ConversationStore::new();
        let mut mode = SessionMode::Input;
        let mut acc = UsageAcc::new();

        apply_updates(
            &store,
            &conv,
            "c1",
            vec![AgentUpdate::Usage {
                model: None,
                input_tokens: Some(10),
                output_tokens: Some(2),
                cached_input_tokens: None,
                cost_usd: None,
                context_tokens: Some(160_000),
                context_window: Some(200_000),
            }],
            &mut mode,
            &mut acc,
        );
        assert!(store
            .get("c1")
            .unwrap()
            .status_line
            .unwrap()
            .context_health
            .is_some());

        apply_updates(
            &store,
            &conv,
            "c1",
            vec![AgentUpdate::Usage {
                model: None,
                input_tokens: Some(20),
                output_tokens: Some(3),
                cached_input_tokens: None,
                cost_usd: None,
                context_tokens: Some(40_000),
                context_window: None,
            }],
            &mut mode,
            &mut acc,
        );
        assert!(
            store
                .get("c1")
                .unwrap()
                .status_line
                .unwrap()
                .context_health
                .is_none(),
            "SessionStore must not resurrect the pair UsageAcc explicitly cleared"
        );

        // A later unrelated cost tick may retain current health, but there is
        // deliberately none after invalidation, so it cannot revive the old pair.
        store.apply_status_line(
            "c1",
            StatusLine {
                cost_usd: Some(1.0),
                ..Default::default()
            },
        );
        assert!(store
            .get("c1")
            .unwrap()
            .status_line
            .unwrap()
            .context_health
            .is_none());
    }

    #[test]
    fn context_tokens_track_latest_not_max() {
        // Compaction shrinks the context — the meter must follow it down.
        let mut acc = UsageAcc::new();
        acc.merge(None, None, None, None, None, Some(150_000), Some(200_000));
        acc.merge(None, None, None, None, None, Some(30_000), None);
        let sl = acc.status_line();
        assert!((sl.context_used_pct.unwrap() - 15.0).abs() < 0.001);
    }

    #[test]
    fn additive_mode_sums_per_message_figures_while_default_maxes() {
        // OpenCode / Pi emit PER-MESSAGE figures. In additive mode the session
        // totals must be the SUM of the messages, not the single biggest one.
        let mut add = UsageAcc::new();
        add.additive();
        add.merge(
            None,
            Some(100),
            Some(10),
            None,
            Some(0.10),
            Some(1_000),
            None,
        );
        add.merge(
            None,
            Some(150),
            Some(20),
            None,
            Some(0.20),
            Some(1_200),
            None,
        );
        assert_eq!(add.input, Some(250), "additive input should sum 100+150");
        assert_eq!(add.output, Some(30), "additive output should sum 10+20");
        assert!(
            add.cost.map(|c| (c - 0.30).abs() < 1e-9).unwrap_or(false),
            "additive cost should sum 0.10+0.20, got {:?}",
            add.cost
        );
        // Context stays LATEST even in additive mode — never summed.
        assert_eq!(
            add.context_tokens,
            Some(1_200),
            "context_tokens must track latest, not sum, in additive mode"
        );

        // Default (Claude/Codex) adapters still MAX cumulative figures.
        let mut def = UsageAcc::new();
        def.merge(None, Some(100), Some(10), None, Some(0.10), None, None);
        def.merge(None, Some(150), Some(20), None, Some(0.20), None, None);
        assert_eq!(def.input, Some(150), "default input should max");
        assert_eq!(def.output, Some(20), "default output should max");
        assert!(
            def.cost.map(|c| (c - 0.20).abs() < 1e-9).unwrap_or(false),
            "default cost should max, got {:?}",
            def.cost
        );
    }

    #[test]
    fn context_window_table_matches_families() {
        assert_eq!(
            context_window_for("anthropic/claude-opus-4-8"),
            Some(200_000)
        );
        assert_eq!(context_window_for("claude-opus-4-8[1m]"), Some(1_000_000));
        // Fable/Mythos are 1M-native with no [1m] marker on the id.
        assert_eq!(context_window_for("claude-fable-5"), Some(1_000_000));
        assert_eq!(context_window_for("claude-mythos-1"), Some(1_000_000));
        assert_eq!(context_window_for("gpt-5-codex"), Some(272_000));
        assert_eq!(context_window_for("google/gemini-2.5-pro"), Some(1_048_576));
        assert_eq!(context_window_for("totally-unknown-model"), None);
    }

    #[test]
    fn requested_window_reads_the_1m_marker_off_bare_aliases() {
        // The marker is now a table row of its own, so the general lookup can
        // answer for the bare alias the composer actually sends too — it used
        // to need a "claude" in the id and returned None here.
        assert_eq!(context_window_for("opus[1m]"), Some(1_000_000));
        assert_eq!(requested_context_window_for("opus[1m]"), Some(1_000_000));
        assert_eq!(requested_context_window_for("sonnet[1m]"), Some(1_000_000));
        assert_eq!(
            requested_context_window_for("claude-opus-5[1m]"),
            Some(1_000_000)
        );
        assert_eq!(requested_context_window_for("fable"), Some(1_000_000));
        // An unmarked alias says NOTHING — not 200k. Callers keep whatever the
        // rates table resolved rather than have a coarse alias pin the window.
        assert_eq!(requested_context_window_for("opus"), None);
        assert_eq!(requested_context_window_for("claude-sonnet-5"), None);
        assert_eq!(requested_context_window_for(""), None);
    }

    #[test]
    fn error_update_surfaces_conversation_item() {
        // A managed-provider Error must reach the GUI as a conversation item,
        // not vanish into a log line.
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let mut mode = SessionMode::Unknown;
        let mut acc = UsageAcc::new();
        apply_updates(
            &store,
            &conv,
            "s-err",
            vec![AgentUpdate::Error("boom: model overloaded".into())],
            &mut mode,
            &mut acc,
        );
        let (_seq, items) = conv
            .snapshot("s-err")
            .expect("conversation exists for session");
        assert_eq!(items.len(), 1, "one item surfaced for the error");
        match &items[0] {
            ConversationItem::AssistantText { text, .. } => {
                assert!(
                    text.contains("boom: model overloaded"),
                    "error text carried through: {text}"
                );
            }
            other => panic!("expected AssistantText, got {other:?}"),
        }
    }

    /// The WRITER half of contracts/agent-error-marker-cases.json.
    ///
    /// There is no structured error field on the wire: an AgentUpdate::Error
    /// becomes an ordinary assistant turn prefixed with a marker (see the arm
    /// in apply_updates for why). The hub's worker-failure reader reads that
    /// prefix to tell a worker that DIED from one that FINISHED — a manager
    /// that cannot tell those apart records a crash as a landed outcome — so
    /// the prefix is a cross-process contract, and this pins our side of it
    /// against the same fixture the reader's test (services/hub-rs/tests/wakes.rs)
    /// loads.
    #[test]
    fn error_marker_matches_the_cross_language_contract() {
        const FIXTURE: &str = include_str!("../../../../contracts/agent-error-marker-cases.json");
        let spec: serde_json::Value =
            serde_json::from_str(FIXTURE).expect("agent-error-marker-cases.json parses");
        let marker = spec["marker"].as_str().expect("fixture has a marker");

        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let mut mode = SessionMode::Unknown;
        let mut acc = UsageAcc::new();
        apply_updates(
            &store,
            &conv,
            "s-marker",
            vec![AgentUpdate::Error("Credit balance is too low.".into())],
            &mut mode,
            &mut acc,
        );
        let (_seq, items) = conv.snapshot("s-marker").expect("conversation exists");
        match &items[0] {
            ConversationItem::AssistantText { text, .. } => {
                assert_eq!(
                    text.as_str(),
                    format!("{marker}Credit balance is too low.\n"),
                    "the error turn must be spelled exactly as the contract's marker + message; \
                     changing it here silently blinds the hub's finished-vs-failed check"
                );
                // The trailing newline is the ONLY thing allowed past the
                // message, and it must not disturb the reader: the fixture's
                // own whitespace case pins that a padded turn still matches,
                // and workerFailure.errorMarkerReason trims and reads one line.
                assert_eq!(
                    text.trim_end(),
                    format!("{marker}Credit balance is too low."),
                    "nothing but trailing whitespace may follow the message"
                );
            }
            other => panic!("expected AssistantText, got {other:?}"),
        }

        // Every fixture case the READER must call a failure has to be a string
        // this writer could actually have produced: marker-led. (The non-failure
        // cases are deliberately shapes we never emit.)
        for case in spec["cases"].as_array().expect("fixture has cases") {
            if case["failed"].as_bool() == Some(true) {
                let msg = case["finalMessage"].as_str().unwrap_or_default();
                assert!(
                    msg.trim_start().starts_with(marker),
                    "fixture case {:?} is marked failed but does not lead with the marker this \
                     writer emits",
                    case["name"]
                );
            }
        }
    }

    /// DEFECT 2 — "the session state lies". A `Busy` update (the CLI's
    /// `system`/`status:requesting` and `stream_event`/`message_start` frames
    /// both translate to one) arriving while an approval is parked used to
    /// call `set_managed_mode(Responding, None)`: the session then reported
    /// `responding` — which `sessions.snapshots` surfaces as `streaming` — while the
    /// CLI was still blocked on an unanswered `can_use_tool`, AND the pending
    /// card it needed to answer was dropped on the way through.
    #[test]
    fn busy_never_demotes_a_parked_approval_or_question() {
        for (mode, pending) in [
            (
                SessionMode::Approval,
                Pending::Approval {
                    tool: Some("Read".into()),
                    summary: Some("~/.workspacer/brief.md".into()),
                    raw: serde_json::json!({ "tool_name": "Read" }),
                },
            ),
            (
                SessionMode::Question,
                Pending::Question {
                    questions: vec![],
                    raw: serde_json::Value::Null,
                },
            ),
        ] {
            let store = SessionStore::new();
            let conv = ConversationStore::new();
            store.register_managed("s-block", "/tmp/proj", "claude");
            store.set_managed_mode(
                "s-block",
                mode,
                PendingWrite::Park(PendingOwner::Primary, pending),
            );
            let mut cur = mode;
            let mut acc = UsageAcc::new();

            apply_updates(
                &store,
                &conv,
                "s-block",
                vec![AgentUpdate::Busy],
                &mut cur,
                &mut acc,
            );

            let state = store.get("s-block").expect("session exists");
            assert_eq!(
                state.mode, mode,
                "a Busy ping must not report work while the agent is blocked on the user"
            );
            assert_eq!(cur, mode, "the driver's own mode tracker must agree");
            assert!(
                state.pending().is_some(),
                "the pending card must survive — without it the block is unanswerable"
            );
        }
    }

    /// The other half of the same guard: a batch that genuinely raises an
    /// approval still lands it, whichever order the updates arrive in, and a
    /// real turn end (`Idle`, from a `result` frame) still clears the pause.
    #[test]
    fn approval_still_lands_and_a_real_turn_end_still_clears_it() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed("s-mix", "/tmp/proj", "claude");
        let mut cur = SessionMode::Responding;
        let mut acc = UsageAcc::new();

        // Busy first, PermissionPending second — the pending still wins.
        apply_updates(
            &store,
            &conv,
            "s-mix",
            vec![
                AgentUpdate::Busy,
                AgentUpdate::PermissionPending {
                    id: None,
                    tool: Some("Read".into()),
                    summary: None,
                    raw: serde_json::json!({}),
                },
            ],
            &mut cur,
            &mut acc,
        );
        assert_eq!(cur, SessionMode::Approval);
        assert!(store.get("s-mix").is_some_and(|s| s.pending().is_some()));

        // A `result` frame is the CLI saying the turn is over — that must
        // still be able to release the pause, or a session could never leave
        // Approval after an interrupt.
        apply_updates(
            &store,
            &conv,
            "s-mix",
            vec![AgentUpdate::Idle],
            &mut cur,
            &mut acc,
        );
        assert_eq!(cur, SessionMode::Input);
        assert!(store.get("s-mix").is_some_and(|s| s.pending().is_none()));
    }

    #[test]
    fn claude_capabilities_publish_the_composer_slash_commands() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed("s-cmd", "/tmp/proj", "claude");
        let caps = Capabilities {
            inventory: Some(crate::session::state::ContextInventory {
                slash_commands: vec!["compact".into()],
                ..Default::default()
            }),
            ..Default::default()
        };
        apply_updates(
            &store,
            &conv,
            "s-cmd",
            vec![AgentUpdate::Capabilities(caps)],
            &mut SessionMode::Input,
            &mut UsageAcc::new(),
        );
        let state = crate::session::snapshot::SessionSnapshot::from_state(
            &store.get("s-cmd").unwrap(),
            None,
        )
        .to_value();
        assert_eq!(
            state["slash_commands"],
            serde_json::json!([{ "name": "compact", "insert": "/compact", "kind": "command" }])
        );
    }

    #[test]
    fn claude_command_catalog_lists_mcp_prompts_before_init_and_describes_them_after() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed("s-mcp", "/tmp/proj", "claude");
        let mut acc = UsageAcc::new();
        let mut mode = SessionMode::Input;
        let menu = |store: &SessionStore| {
            crate::session::snapshot::SessionSnapshot::from_state(
                &store.get("s-mcp").unwrap(),
                None,
            )
            .to_value()["slash_commands"]
                .clone()
        };
        // `commands_changed` as CLI 2.1.332 sends it once a server connects,
        // before any turn (and so before any init frame).
        apply_updates(
            &store,
            &conv,
            "s-mcp",
            vec![AgentUpdate::CommandCatalog(serde_json::json!([
                { "name": "compact", "description": "Free up context", "argumentHint": "" },
                { "name": "demo:greet (MCP)", "description": "Greet someone by name", "argumentHint": "" }
            ]))],
            &mut mode,
            &mut acc,
        );
        assert_eq!(
            menu(&store),
            serde_json::json!([
                { "name": "compact", "insert": "/compact", "description": "Free up context", "kind": "command" },
                { "name": "mcp__demo__greet", "insert": "/mcp__demo__greet",
                  "description": "Greet someone by name", "kind": "command" }
            ])
        );
        // The first turn's init names the prompt; the catalog still describes it.
        let caps = Capabilities {
            inventory: Some(crate::session::state::ContextInventory {
                slash_commands: vec!["compact".into(), "mcp__demo__greet".into()],
                ..Default::default()
            }),
            ..Default::default()
        };
        apply_updates(
            &store,
            &conv,
            "s-mcp",
            vec![AgentUpdate::Capabilities(caps)],
            &mut mode,
            &mut acc,
        );
        assert_eq!(
            menu(&store)[1],
            serde_json::json!({ "name": "mcp__demo__greet", "insert": "/mcp__demo__greet",
              "description": "Greet someone by name", "kind": "command" })
        );
    }

    /// A catalog that arrives before init has to guess between the readings
    /// of a colon-holding MCP name (last colon first). When init later names
    /// the other reading, the stored catalog is re-resolved against it, so
    /// the command init lists keeps its description.
    #[test]
    fn a_later_init_re_resolves_the_catalog_s_mcp_names() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed("s-colon", "/tmp/proj", "claude");
        let mut acc = UsageAcc::new();
        let mut mode = SessionMode::Input;
        let menu = |store: &SessionStore| {
            crate::session::snapshot::SessionSnapshot::from_state(
                &store.get("s-colon").unwrap(),
                None,
            )
            .to_value()["slash_commands"]
                .clone()
        };
        apply_updates(
            &store,
            &conv,
            "s-colon",
            vec![AgentUpdate::CommandCatalog(serde_json::json!([
                { "name": "plugin:p:srv:greet (MCP)", "description": "Plugin greet" },
                { "name": "a:b:c (MCP)", "description": "Odd prompt" }
            ]))],
            &mut mode,
            &mut acc,
        );
        assert_eq!(
            menu(&store),
            serde_json::json!([
                { "name": "mcp__plugin_p_srv__greet", "insert": "/mcp__plugin_p_srv__greet",
                  "description": "Plugin greet", "kind": "command" },
                { "name": "mcp__a_b__c", "insert": "/mcp__a_b__c",
                  "description": "Odd prompt", "kind": "command" }
            ])
        );
        let caps = Capabilities {
            inventory: Some(crate::session::state::ContextInventory {
                slash_commands: vec!["mcp__plugin_p_srv__greet".into(), "mcp__a__b:c".into()],
                ..Default::default()
            }),
            ..Default::default()
        };
        apply_updates(
            &store,
            &conv,
            "s-colon",
            vec![AgentUpdate::Capabilities(caps)],
            &mut mode,
            &mut acc,
        );
        assert_eq!(
            menu(&store),
            serde_json::json!([
                { "name": "mcp__plugin_p_srv__greet", "insert": "/mcp__plugin_p_srv__greet",
                  "description": "Plugin greet", "kind": "command" },
                { "name": "mcp__a__b:c", "insert": "/mcp__a__b:c",
                  "description": "Odd prompt", "kind": "command" }
            ])
        );
    }

    #[test]
    fn apply_updates_plan_stores_state_and_pushes_conversation_item() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed("s-plan", "/tmp/proj", "codex");
        let mut mode = SessionMode::Input;
        let mut acc = UsageAcc::new();
        let plan = Plan {
            steps: vec![
                PlanStep {
                    content: "explore".into(),
                    status: PlanStatus::Completed,
                    active_form: None,
                },
                PlanStep {
                    content: "build".into(),
                    status: PlanStatus::InProgress,
                    active_form: None,
                },
            ],
            updated_at: None,
        };
        apply_updates(
            &store,
            &conv,
            "s-plan",
            vec![AgentUpdate::Plan(plan.clone())],
            &mut mode,
            &mut acc,
        );
        // Stored on the session state...
        assert_eq!(store.get("s-plan").and_then(|s| s.plan), Some(plan));
        // ...and pushed as a conversation item.
        let (_seq, items) = conv.snapshot("s-plan").expect("conversation exists");
        assert!(items
            .iter()
            .any(|i| matches!(i, ConversationItem::Plan { steps, .. } if steps.len() == 2)));
    }

    /// Reasoning lands as its own items; a provider's completed copy of a
    /// block that already streamed is dropped.
    #[test]
    fn apply_updates_reasoning_streams_and_never_repeats_a_block() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed("s-r", "/tmp/proj", "codex");
        let mut mode = SessionMode::Input;
        let mut acc = UsageAcc::new();
        let reasoning = |id: &str, text: &str, complete| AgentUpdate::Reasoning {
            item_id: id.into(),
            text: text.into(),
            complete,
        };
        let mut apply = |updates| apply_updates(&store, &conv, "s-r", updates, &mut mode, &mut acc);
        apply(vec![
            reasoning("r1", "Plan", false),
            reasoning("r1", "ning.", false),
        ]);
        apply(vec![reasoning("r1", "Planning.", true)]);
        // A block that never streamed is shown from its completed item.
        apply(vec![reasoning("r2", "Whole block.", true)]);
        apply(vec![reasoning("r3", "", false)]);
        let (_, items) = conv.snapshot("s-r").unwrap();
        let texts: Vec<_> = items
            .iter()
            .filter_map(|i| match i {
                ConversationItem::Reasoning { item_id, text, .. } => {
                    Some(format!("{item_id}={text}"))
                }
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["r1=Planning.", "r2=Whole block."]);
        assert!(!items
            .iter()
            .any(|i| matches!(i, ConversationItem::AssistantText { .. })));
    }

    /// Compaction drives the row (`compacting`, `compaction_count`,
    /// `last_compact_at`) and leaves ONE boundary per compaction even when a
    /// provider reports it twice.
    #[test]
    fn apply_updates_compaction_flag_and_single_boundary() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed("s-c", "/tmp/proj", "codex");
        let mut mode = SessionMode::Input;
        let mut acc = UsageAcc::new();
        let boundary = |legacy| AgentUpdate::Compacted {
            trigger: None,
            pre_tokens: None,
            post_tokens: None,
            legacy,
        };
        let mut apply = |updates| apply_updates(&store, &conv, "s-c", updates, &mut mode, &mut acc);
        apply(vec![AgentUpdate::Compacting(true)]);
        assert!(store.get("s-c").unwrap().compacting);
        apply(vec![boundary(false)]);
        apply(vec![boundary(true)]);
        let row = store.get("s-c").unwrap();
        assert!(!row.compacting);
        assert_eq!(
            row.compaction_count, 1,
            "the deprecated duplicate is not a second compaction"
        );
        assert!(row.last_compact_at.is_some());
        let boundaries = conv
            .snapshot("s-c")
            .unwrap()
            .1
            .iter()
            .filter(|i| matches!(i, ConversationItem::Compaction { .. }))
            .count();
        assert_eq!(boundaries, 1);
        // An old server that only sends the deprecated notification still
        // gets its boundary.
        let conv = ConversationStore::new();
        apply_updates(
            &store,
            &conv,
            "s-c",
            vec![boundary(true)],
            &mut mode,
            &mut acc,
        );
        assert_eq!(store.get("s-c").unwrap().compaction_count, 2);
        // A failed compaction only clears the flag.
        apply_updates(
            &store,
            &conv,
            "s-c",
            vec![AgentUpdate::Compacting(true)],
            &mut mode,
            &mut acc,
        );
        apply_updates(
            &store,
            &conv,
            "s-c",
            vec![AgentUpdate::Compacting(false)],
            &mut mode,
            &mut acc,
        );
        let row = store.get("s-c").unwrap();
        assert!(!row.compacting);
        assert_eq!(row.compaction_count, 2);
    }

    /// An interrupted compaction never sends its closing status: the turn's
    /// end clears the flag (the message queue waits on it), and so does the
    /// session ending.
    #[test]
    fn an_interrupted_compaction_does_not_leave_compacting_up() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed("s-i", "/tmp/proj", "claude");
        let mut mode = SessionMode::Responding;
        let mut acc = UsageAcc::new();
        apply_updates(
            &store,
            &conv,
            "s-i",
            vec![AgentUpdate::Compacting(true)],
            &mut mode,
            &mut acc,
        );
        assert!(store.get("s-i").unwrap().compacting);
        // The user's Esc: an aborted turn's `result` is just Idle.
        apply_updates(
            &store,
            &conv,
            "s-i",
            vec![AgentUpdate::Idle],
            &mut mode,
            &mut acc,
        );
        let row = store.get("s-i").unwrap();
        assert!(!row.compacting, "the turn end closes the bracket");
        assert_eq!(
            row.compaction_count, 0,
            "an aborted compaction is not counted"
        );
        // A boundary and the turn's Idle in one batch still count once.
        apply_updates(
            &store,
            &conv,
            "s-i",
            vec![
                AgentUpdate::Compacted {
                    trigger: Some("manual".into()),
                    pre_tokens: None,
                    post_tokens: None,
                    legacy: false,
                },
                AgentUpdate::Idle,
            ],
            &mut mode,
            &mut acc,
        );
        assert_eq!(store.get("s-i").unwrap().compaction_count, 1);
        // A session that ends mid-compaction is not left compacting.
        apply_updates(
            &store,
            &conv,
            "s-i",
            vec![AgentUpdate::Compacting(true)],
            &mut mode,
            &mut acc,
        );
        let generation = store.claim_generation("s-i");
        assert!(store.deregister_managed("s-i", generation));
        assert!(!store.get("s-i").unwrap().compacting);
    }

    #[test]
    fn plan_from_value_reads_shapes_and_rejects_non_plans() {
        // `update_plan` args shape.
        let p = plan_from_value(&serde_json::json!({ "plan": [
            { "step": "a", "status": "in_progress" }
        ]}))
        .expect("plan shape parses");
        assert_eq!(p.steps.len(), 1);
        assert_eq!(p.steps[0].status, PlanStatus::InProgress);
        // todo-list shape with a boolean completed flag.
        let p = plan_from_value(&serde_json::json!({ "items": [
            { "text": "a", "completed": true }
        ]}))
        .expect("todo shape parses");
        assert_eq!(p.steps[0].status, PlanStatus::Completed);
        // A non-plan value is rejected (safe to probe any item).
        assert!(plan_from_value(&serde_json::json!({ "command": ["ls"] })).is_none());
        assert!(plan_from_value(&serde_json::json!({ "plan": [] })).is_none());
    }

    #[test]
    fn conversation_item_mapping() {
        assert!(matches!(
            conversation_item(&AgentUpdate::AssistantText("x".into())),
            Some(ConversationItem::AssistantText { .. })
        ));
        assert!(matches!(
            conversation_item(&AgentUpdate::UserText("x".into())),
            Some(ConversationItem::UserMessage { .. })
        ));
        assert!(conversation_item(&AgentUpdate::Idle).is_none());
        assert!(conversation_item(&AgentUpdate::Busy).is_none());
        // Plan is applied via set_plan, never mapped to a plain conversation item.
        assert!(conversation_item(&AgentUpdate::Plan(Plan {
            steps: vec![],
            updated_at: None,
        }))
        .is_none());
    }

    #[test]
    fn usage_acc_takes_max_and_latest_model() {
        let mut acc = UsageAcc::new();
        acc.merge(
            Some("a".into()),
            Some(100),
            Some(10),
            None,
            Some(0.1),
            None,
            None,
        );
        acc.merge(
            Some("b".into()),
            Some(80),
            Some(20),
            None,
            Some(0.2),
            None,
            None,
        );
        // model = latest, tokens/cost = max (never regress mid-turn).
        assert_eq!(acc.model.as_deref(), Some("b"));
        assert_eq!(acc.input, Some(100));
        assert_eq!(acc.output, Some(20));
        assert_eq!(acc.cost, Some(0.2));
    }
}
