//! Claude *stream* adapter — drive a headless Claude Code session over the
//! CLI's stream-json transport instead of a PTY.
//!
//! `claude --print --input-format stream-json --output-format stream-json
//! --include-partial-messages --verbose --permission-prompt-tool stdio` speaks
//! newline-delimited JSON on stdin/stdout: user messages go in as
//! `{"type":"user",…}` lines, events come out typed (`system` / `stream_event`
//! / `assistant` / `user` / `result` / `rate_limit_event`), and a bidirectional
//! *control protocol* rides the same pipes — the CLI asks us
//! `can_use_tool` (approvals **and** `AskUserQuestion`) as a
//! `control_request` we must answer, and we send it `interrupt` /
//! `set_permission_mode` / `set_model` requests it answers with a
//! `control_response`. All shapes below were captured live against CLI
//! 2.1.201 (see the spike notes in the repo memory).
//!
//! This is a **second transport for the same provider** (`provider: "claude"`,
//! `transport: "stream"`, the desktop app's shipped default; the PTY path stays
//! available behind `transport: "pty"` and untouched). Claude
//! Code still runs the user's hooks for headless sessions, so
//! `SessionStore::ingest` keeps them enrichment-only for stream sessions —
//! the driver owns the mode state machine here.
//!
//! The pure `translate` (event → [`AgentUpdate`]s) is unit-tested; the live
//! driver needs a real `claude` binary.

use crate::background_process::BackgroundCommand;
use crate::child_env::SanitizeChildEnvironment;
use std::collections::{HashMap, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::Context;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use super::elicitation::{self, ElicitationForm, ElicitationReply, FormError};
use super::{apply_updates, note_user_send, set_mode, AgentUpdate, Facade, UsageAcc};
use crate::session::background_tasks;
use crate::session::conversation::{ConversationItem, TaskFold};
use crate::session::state::{
    Capabilities, ContextInventory, ContextItem, Pending, PendingOwner, PendingQuestion,
    PendingWrite, SessionMode, CLAUDE_FIVE_HOUR_WINDOW_MINUTES, CLAUDE_SEVEN_DAY_WINDOW_MINUTES,
};
use crate::session::store::{
    ConfirmedModelSwitch, Delivery, ManagedAnswer, ManagedDecision, ManagedPermissionSwitch,
    ManagedPrompt, ManagedSessionControl, ManagedTaskControl, ManagedTaskStop, MessageSender,
    SessionControlAction,
};
use crate::session::transcript::{blocks, flatten_tool_result, Block};
use crate::session::{ConversationStore, SessionStore};

/// Spawn-time settings for a stream session (the `/sessions/spawn-managed`
/// payload slice this driver consumes).
#[derive(Clone)]
pub struct SpawnConfig {
    pub session_id: String,
    pub cwd: String,
    /// Resolved `claude` binary (falls back to `"claude"` upstream).
    pub bin: String,
    pub model: Option<String>,
    /// Reasoning-effort level (`--effort <level>`: `low`/`medium`/`high`/
    /// `xhigh`/`max`). Applied at spawn; a live change rides the CLI's
    /// `apply_flag_settings {effortLevel}` control request instead (see the
    /// model-switch arm of the driver loop).
    pub effort: Option<String>,
    /// Claude's own `--permission-mode` vocabulary (`acceptEdits`, `plan`, …).
    pub permission_mode: Option<String>,
    /// Resume this prior session id (`--resume <id>`) instead of pinning a
    /// fresh one (`--session-id <session_id>`).
    pub resume: Option<String>,
    /// With `resume`: fork it into this NEW session (`--fork-session`, pinned
    /// to `session_id`) instead of continuing the original.
    pub fork_session: bool,
    /// With `fork_session`: keep the source's history only up to and
    /// including this transcript entry uuid (`--resume-session-at`).
    pub resume_at: Option<String>,
    /// Extra argv appended verbatim (escape hatch for new CLI flags).
    pub extra_args: Vec<String>,
    /// Extra env vars merged on top of the daemon's environment (e.g. a Claude
    /// profile's `CLAUDE_CONFIG_DIR`) — same semantics as the PTY spawn's `env`.
    pub env: HashMap<String, String>,
    /// Skip approvals at the source (`--dangerously-skip-permissions`) AND
    /// auto-answer any `can_use_tool` that still arrives.
    pub yolo: bool,
    pub facade: Facade,
}

// ── Pure translation ─────────────────────────────────────────────────────────

/// Running token totals across the session. The CLI's `result` events carry
/// *per-turn* token counts (verified: turn 1 `input_tokens: 18`, turn 2 `0`,
/// turn 3 `10`), so the driver accumulates them here to feed the status line's
/// cumulative readout. Cost needs no accumulation — `total_cost_usd` is
/// already session-cumulative on the wire.
#[derive(Debug, Default)]
pub struct StreamTotals {
    input: u64,
    output: u64,
    /// The MAIN session's current model, as `system/init` and each
    /// `message_start` name it.
    ///
    /// Kept only so the `result` frame can pick the session's OWN entry out of
    /// `modelUsage`, which is keyed by model id and holds one entry per model
    /// that ran during the turn — the main thread's plus every sub-agent's. See
    /// the `result` arm.
    model: Option<String>,
    /// Latest main-thread input-side occupancy in this turn. The result frame
    /// carries the matching runtime window, so keeping this until that frame
    /// lets the health carrier publish a correlated numerator/denominator pair
    /// without reconstructing either from a percentage.
    ///
    /// Freshness consequence: during a long Claude turn, assistant frames may
    /// update this numerator but cannot publish context health yet because the
    /// matching effective window arrives only on `result`. Consumers therefore
    /// keep the prior result sample until it ages stale, then wait; they must not
    /// treat an in-progress numerator as correlated or as confirmed 0%.
    context_tokens: Option<u64>,
    /// The CLI's incremental task tools (`TaskCreate` / `TaskUpdate` /
    /// `TaskList`) folded into the same session plan `TodoWrite` produces —
    /// the task tools are what Claude Code ships instead of `TodoWrite` now,
    /// and are only present at all because the driver opts in with
    /// `CLAUDE_CODE_ENABLE_TODO_TOOLS` (see [`todo_tools_env`]). Subagent
    /// frames never reach it: `translate` drops them before any arm runs.
    tasks: TaskFold,
    /// What this CLI speaks, learned from `system/init` (see [`CliProtocol`]).
    protocol: CliProtocol,
    /// The API message the current stream events belong to (`message_start`),
    /// for thinking deltas that do not name it themselves.
    message_id: Option<String>,
    /// The latest API message whose thinking streamed as deltas: its whole
    /// thinking block in the `assistant` frame must not be shown again.
    thinking_streamed: Option<String>,
}

/// The protocol facts that decide which optional stream-json fields we may
/// send, learned from the `system/init` frame, plus the uuids we stamped on
/// our own user messages so an interrupt receipt can be matched against them.
#[derive(Debug, Default)]
pub struct CliProtocol {
    /// `claude_code_version`, as `(major, minor, patch)`.
    version: Option<(u32, u32, u32)>,
    /// `system/init.capabilities` (CLI ≥ 2.1.205); empty until init or on an
    /// older CLI.
    capabilities: Vec<String>,
    /// Most recent user-message uuids we sent, oldest first, bounded by
    /// [`SENT_UUIDS_KEPT`].
    sent: VecDeque<String>,
    /// Whether a `system/init` has been seen at all. Until then nothing is
    /// known about the CLI — not even whether a turn is running — so no
    /// optional field is sent and nothing is interrupted (see [`user_frame`]).
    observed_init: bool,
    /// We just interrupted an older CLI on behalf of a `now` message and wrote
    /// that message right behind it. The aborted turn's `result` is then not
    /// the end of work — our message's turn follows — so its Idle is
    /// swallowed instead of flashing the session idle (see `handle_line`).
    fallback_interrupt_owed: bool,
}

/// The first CLI whose `priority: "now"` + `origin: {kind: "human"}` moves
/// background-capable work aside instead of only interrupting (Agent SDK
/// reference, `SDKUserMessage.priority`).
const PRIORITY_NOW_MIN_VERSION: (u32, u32, u32) = (2, 1, 286);

/// How many sent uuids an interrupt receipt can be matched against.
const SENT_UUIDS_KEPT: usize = 64;

impl CliProtocol {
    pub(super) fn observe_init(&mut self, init: &Value) {
        self.observed_init = true;
        if let Some(version) = init
            .get("claude_code_version")
            .and_then(Value::as_str)
            .and_then(parse_cli_version)
        {
            self.version = Some(version);
        }
        if let Some(caps) = init.get("capabilities").and_then(Value::as_array) {
            self.capabilities = caps
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
        }
    }

    pub(super) fn has_capability(&self, name: &str) -> bool {
        self.capabilities.iter().any(|c| c == name)
    }

    /// Whether `priority` / `origin` on a user message mean what we intend.
    ///
    /// The version is the primary gate: a parseable `claude_code_version`
    /// decides on its own. Only when the version is missing or unparseable
    /// does the `interrupt_send_now_v1` capability vouch for it — it is not in
    /// the published SDK reference, but CLI 2.1.299's init frame advertises it
    /// (observed live 2026-10-13, beside `interrupt_receipt_v1`,
    /// `interrupt_cancel_queued_v1` and `msg_lifecycle_v1`), and its bundled
    /// description is the send-now behaviour itself.
    fn priority_supported(&self) -> bool {
        match self.version {
            Some(version) => version >= PRIORITY_NOW_MIN_VERSION,
            None => self.has_capability("interrupt_send_now_v1"),
        }
    }

    /// Whether `uuid` names a message we sent (within [`SENT_UUIDS_KEPT`]).
    pub(super) fn sent_by_us(&self, uuid: &str) -> bool {
        self.sent.iter().any(|s| s == uuid)
    }

    pub(super) fn remember_sent(&mut self, uuid: String) {
        if self.sent.len() == SENT_UUIDS_KEPT {
            self.sent.pop_front();
        }
        self.sent.push_back(uuid);
    }

    /// The uuids in an interrupt receipt list that are messages WE sent; the
    /// CLI may list uuids it enqueued itself (scheduled triggers), which are
    /// not ours to reason about.
    pub(super) fn ours(&self, list: Option<&Value>) -> Vec<String> {
        list.and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|u| self.sent.iter().any(|s| s == u))
            .map(str::to_owned)
            .collect()
    }
}

/// `"2.1.296"` (tolerating a `-suffix`) → `(2, 1, 296)`.
pub(super) fn parse_cli_version(raw: &str) -> Option<(u32, u32, u32)> {
    let core = raw.trim().split(['-', '+', ' ']).next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u32>().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

/// One chat message as a stream-json user frame, and whether the CLI must be
/// interrupted first for it to land the way `delivery` asks.
///
/// Every frame carries a fresh `uuid` (interrupt receipts name messages by
/// it). On a CLI that understands priorities, `steer` is an explicit
/// `priority: "next"` and `now` is `priority: "now"` — plus
/// `origin: {kind: "human"}` only when a person sent it; an agent's `now`
/// must not claim to be the user. On a CLI known NOT to understand them both
/// fields are omitted (absent priority already means "next") and `now` on a
/// busy session becomes an interrupt followed by the message.
///
/// Before any `system/init` the CLI is unknown, and the first turn may not
/// even have started: an interrupt then aborts that turn as soon as it starts
/// and the messages in it get no response (SDK reference,
/// `SDKControlInterruptResponse`). So a pre-init `now` is sent plain — no
/// priority, no interrupt — and is read as soon as running tools finish.
fn user_frame(
    text: &str,
    uuid: &str,
    delivery: Delivery,
    sender: MessageSender,
    protocol: &CliProtocol,
    busy: bool,
) -> (bool, Value) {
    let mut frame = json!({
        "type": "user",
        "uuid": uuid,
        "message": { "role": "user", "content": [ { "type": "text", "text": text } ] }
    });
    if !protocol.observed_init {
        return (false, frame);
    }
    if protocol.priority_supported() {
        match delivery {
            Delivery::Steer => frame["priority"] = json!("next"),
            Delivery::Now => {
                frame["priority"] = json!("now");
                if sender == MessageSender::Human {
                    frame["origin"] = json!({ "kind": "human" });
                }
            }
        }
        return (false, frame);
    }
    (delivery == Delivery::Now && busy, frame)
}

/// One caller waiting on a live switch that may take more than one control
/// request (model AND effort): resolves once every request answered, with
/// the first refusal if any.
#[derive(Debug, Clone)]
struct SwitchAck(Arc<std::sync::Mutex<SwitchAckState>>);

#[derive(Debug)]
struct SwitchAckState {
    remaining: usize,
    error: Option<String>,
    reply: Option<tokio::sync::oneshot::Sender<Result<(), String>>>,
}

impl SwitchAck {
    fn new(requests: usize, reply: tokio::sync::oneshot::Sender<Result<(), String>>) -> Self {
        let ack = Self(Arc::new(std::sync::Mutex::new(SwitchAckState {
            remaining: requests,
            error: None,
            reply: Some(reply),
        })));
        if requests == 0 {
            ack.settle(None);
        }
        ack
    }

    fn settle(&self, error: Option<String>) {
        let mut state = self.0.lock().unwrap();
        state.remaining = state.remaining.saturating_sub(1);
        if state.error.is_none() {
            state.error = error;
        }
        if state.remaining == 0 {
            if let Some(reply) = state.reply.take() {
                let _ = reply.send(state.error.take().map_or(Ok(()), Err));
            }
        }
    }
}

/// The env var that opts a headless session into Claude Code's task tools
/// (`TaskCreate` / `TaskGet` / `TaskUpdate` / `TaskList`). Without it they are
/// ABSENT on Opus/Sonnet/Haiku 5.5 and any model id the CLI doesn't recognise,
/// so the session plan would never fill.
pub(crate) const TODO_TOOLS_ENV: &str = "CLAUDE_CODE_ENABLE_TODO_TOOLS";

/// The `(key, value)` to add to the child's environment, or `None` when the
/// caller (spawn `env`, e.g. a profile) or the daemon's own environment
/// already chose a value — a user's explicit `0` must win.
pub(crate) fn todo_tools_env(
    spawn_env: &HashMap<String, String>,
    inherited: Option<std::ffi::OsString>,
) -> Option<(&'static str, &'static str)> {
    env_default(TODO_TOOLS_ENV, "1", spawn_env, inherited)
}

/// The env var that turns on file checkpoints for a headless session, which
/// `rewind_files` restores from. Interactive Claude Code checkpoints by
/// default; print mode only with this set (the Agent SDK's
/// `enableFileCheckpointing` sets exactly this, to `"true"`).
const FILE_CHECKPOINTING_ENV: &str = "CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING";

/// [`FILE_CHECKPOINTING_ENV`] on, unless the caller or the daemon's own
/// environment chose a value (and `CLAUDE_CODE_DISABLE_FILE_CHECKPOINTING`
/// still wins inside the CLI).
fn file_checkpointing_env(
    spawn_env: &HashMap<String, String>,
    inherited: Option<std::ffi::OsString>,
) -> Option<(&'static str, &'static str)> {
    env_default(FILE_CHECKPOINTING_ENV, "true", spawn_env, inherited)
}

fn env_default(
    key: &'static str,
    value: &'static str,
    spawn_env: &HashMap<String, String>,
    inherited: Option<std::ffi::OsString>,
) -> Option<(&'static str, &'static str)> {
    (!spawn_env.contains_key(key) && inherited.is_none()).then_some((key, value))
}

/// Translate one stdout event into typed updates. Pure and total: unknown
/// types / missing fields yield an empty/partial result. `totals` accumulates
/// the per-turn token counts `result` events carry (see [`StreamTotals`]).
pub fn translate(value: &Value, totals: &mut StreamTotals) -> Vec<AgentUpdate> {
    let mut out = Vec::new();
    // Sub-agent (Task tool) traffic is tagged with the spawning tool_use id —
    // it belongs to the sub-agent's own run, not the main timeline (the same
    // filter the transcript tailer applies via `isSidechain`).
    if value
        .get("parent_tool_use_id")
        .is_some_and(|p| !p.is_null())
    {
        return out;
    }
    match value.get("type").and_then(Value::as_str).unwrap_or("") {
        "system" => match value.get("subtype").and_then(Value::as_str).unwrap_or("") {
            // Start of every turn: names the session's current model, and (once)
            // enumerates the session's capabilities.
            "init" => {
                if let Some(model) = value.get("model").and_then(Value::as_str) {
                    totals.model = Some(model.to_string());
                    out.push(usage_model(model));
                }
                totals.protocol.observe_init(value);
                out.push(AgentUpdate::Capabilities(capabilities_from_init(value)));
            }
            // The CLI's command list changed: sent after `initialize` and
            // again as MCP servers connect, carrying their prompts (as
            // `srv:prompt (MCP)`) with descriptions. Init names commands only
            // once a turn starts; this is what fills the menu before that.
            "commands_changed" => {
                if let Some(commands) = value.get("commands").filter(|c| c.is_array()) {
                    out.push(AgentUpdate::CommandCatalog(commands.clone()));
                }
            }
            // The CLI is calling the API — the turn is running.
            "status" if value.get("status").and_then(Value::as_str) == Some("requesting") => {
                out.push(AgentUpdate::Busy);
            }
            // Compaction brackets (`SDKStatusMessage`): `compacting` starts
            // it; an explicit `status: null` ends it (observed live on CLI
            // 2.1.299 for `/compact`: `{status: null, compact_result:
            // "success"}`, then the `compact_boundary` below). A null that
            // ends nothing is harmless: the store only broadcasts a change.
            "status" if value.get("status").and_then(Value::as_str) == Some("compacting") => {
                out.push(AgentUpdate::Compacting(true));
            }
            "status" if value.get("status").is_some_and(Value::is_null) => {
                out.push(AgentUpdate::Compacting(false));
            }
            // `SDKCompactBoundaryMessage`: the conversation was summarized
            // here, manually (`/compact`) or automatically.
            "compact_boundary" => {
                if let ConversationItem::Compaction {
                    trigger,
                    pre_tokens,
                    post_tokens,
                    ..
                } = crate::session::conversation::compaction_item(value, None)
                {
                    out.push(AgentUpdate::Compacted {
                        trigger,
                        pre_tokens,
                        post_tokens,
                        legacy: false,
                    });
                }
            }
            _ => {}
        },
        // Live streaming: text grows token by token, and so does thinking —
        // into its own reasoning item, never the assistant text. Signature /
        // tool-input deltas are skipped (tool calls land whole via the
        // `assistant` block events).
        "stream_event" => {
            let event = value.get("event").unwrap_or(&Value::Null);
            match event.get("type").and_then(Value::as_str).unwrap_or("") {
                "message_start" => {
                    out.push(AgentUpdate::Busy);
                    let message = event.get("message");
                    if let Some(id) = message.and_then(|m| m.get("id")).and_then(Value::as_str) {
                        totals.message_id = Some(id.to_string());
                    }
                    if let Some(model) =
                        message.and_then(|m| m.get("model")).and_then(Value::as_str)
                    {
                        totals.model = Some(model.to_string());
                        out.push(usage_model(model));
                    }
                }
                "content_block_delta" => {
                    let delta = event.get("delta").unwrap_or(&Value::Null);
                    let text = |key: &str| {
                        delta
                            .get(key)
                            .and_then(Value::as_str)
                            .filter(|t| !t.is_empty())
                    };
                    match delta.get("type").and_then(Value::as_str) {
                        Some("text_delta") => {
                            if let Some(text) = text("text") {
                                out.push(AgentUpdate::AssistantText(text.to_string()));
                            }
                        }
                        // Thinking text, when the model and display mode show
                        // it. Current models default to an omitted display
                        // (`thinking_display: "updates"`): the deltas carry
                        // only `estimated_tokens` and an empty `thinking`,
                        // which produces nothing here (observed live on CLI
                        // 2.1.299 with Haiku 5.5).
                        Some("thinking_delta") => {
                            if let Some(text) = text("thinking") {
                                let message = value
                                    .get("api_message_id")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned)
                                    .or_else(|| totals.message_id.clone())
                                    .unwrap_or_default();
                                let index = event.get("index").and_then(Value::as_u64).unwrap_or(0);
                                totals.thinking_streamed = Some(message.clone());
                                out.push(AgentUpdate::Reasoning {
                                    item_id: format!("{message}:{index}"),
                                    text: text.to_string(),
                                    complete: false,
                                });
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        // One completed content block per event (verified NOT cumulative).
        // Text blocks are skipped — their content already streamed in via
        // text_deltas above. Tool uses land here, whole; TodoWrite becomes the
        // session plan. The riding `usage` is the latest API call's request —
        // i.e. what's occupying the context window right now.
        "assistant" => {
            let Some(msg) = value.get("message") else {
                return out;
            };
            // Task tools still show as tool cards (like the PTY transcript);
            // the plan is their folded state.
            if totals.tasks.fold_row(value) {
                out.push(AgentUpdate::Plan(totals.tasks.to_plan(None)));
            }
            let message_id = msg.get("id").and_then(Value::as_str).unwrap_or_default();
            for b in blocks(msg.get("content").unwrap_or(&Value::Null)) {
                // A thinking block whose text did NOT already stream (no
                // partial messages for it): the whole block lands here.
                // Redacted / omitted blocks carry only a signature.
                if let Block::Thinking { text } = b {
                    if !text.trim().is_empty()
                        && totals.thinking_streamed.as_deref() != Some(message_id)
                    {
                        out.push(AgentUpdate::Reasoning {
                            item_id: message_id.to_string(),
                            text: text.to_string(),
                            complete: false,
                        });
                    }
                    continue;
                }
                if let Block::ToolUse { name, input, id } = b {
                    if name == "TodoWrite" {
                        if let Some(plan) = super::plan_from_value(input) {
                            out.push(AgentUpdate::Plan(plan));
                        }
                        continue;
                    }
                    out.push(AgentUpdate::ToolUse {
                        id: id.map(str::to_owned).unwrap_or_default(),
                        name: name.to_string(),
                        input: input.clone(),
                    });
                }
            }
            if let Some(context_tokens) = context_tokens_from(msg.get("usage")) {
                totals.context_tokens = Some(context_tokens);
                // The request this frame answers read or wrote the prompt
                // cache, which is what keeps it warm.
                out.push(AgentUpdate::ApiRequest {
                    at_ms: None,
                    message_id: msg.get("id").and_then(Value::as_str).map(str::to_owned),
                    ttl_seconds: msg
                        .get("usage")
                        .and_then(crate::session::prompt_cache::ttl_of),
                    context_tokens,
                    model: msg.get("model").and_then(Value::as_str).map(str::to_owned),
                });
                out.push(AgentUpdate::Usage {
                    model: msg.get("model").and_then(Value::as_str).map(str::to_owned),
                    input_tokens: None,
                    output_tokens: None,
                    cached_input_tokens: None,
                    cost_usd: None,
                    context_tokens: Some(context_tokens),
                    context_window: None,
                });
            }
        }
        // Tool results ride back as synthetic user messages. Plain user text
        // here is an echo of what we already pushed on send — skip it.
        "user" => {
            let Some(msg) = value.get("message") else {
                return out;
            };
            // A TaskCreate result assigns the task id (structured as
            // `tool_use_result.task.id`); a TaskList result is a snapshot.
            let plan = totals
                .tasks
                .fold_row(value)
                .then(|| AgentUpdate::Plan(totals.tasks.to_plan(None)));
            for b in blocks(msg.get("content").unwrap_or(&Value::Null)) {
                if let Block::ToolResult {
                    content,
                    is_error,
                    tool_use_id: Some(tid),
                } = b
                {
                    out.push(AgentUpdate::ToolResult {
                        tool_use_id: tid.to_string(),
                        content: flatten_tool_result(content),
                        is_error,
                    });
                }
            }
            out.extend(plan);
        }
        // Turn over: ready for input again, plus the turn's telemetry.
        // `total_cost_usd` is cumulative; token counts are per-turn and get
        // accumulated into `totals`. An interrupted turn reports
        // `error_during_execution` with `terminal_reason: "aborted_streaming"`
        // — that's the user's own Esc, not an error worth surfacing.
        "result" => {
            let usage = value.get("usage");
            let pick = |k: &str| usage.and_then(|u| u.get(k)).and_then(Value::as_u64);
            totals.input += pick("input_tokens").unwrap_or(0);
            totals.output += pick("output_tokens").unwrap_or(0);
            let context_window =
                context_window_from_model_usage(value.get("modelUsage"), totals.model.as_deref());
            out.push(AgentUpdate::Usage {
                model: None,
                input_tokens: Some(totals.input),
                output_tokens: Some(totals.output),
                cached_input_tokens: None,
                cost_usd: value.get("total_cost_usd").and_then(Value::as_f64),
                context_tokens: totals.context_tokens,
                context_window,
            });
            totals.context_tokens = None;
            let aborted =
                value.get("terminal_reason").and_then(Value::as_str) == Some("aborted_streaming");
            if value
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                && !aborted
            {
                let msg = value
                    .get("errors")
                    .and_then(Value::as_array)
                    .and_then(|e| e.first())
                    .and_then(Value::as_str)
                    .or_else(|| value.get("result").and_then(Value::as_str))
                    .or_else(|| value.get("subtype").and_then(Value::as_str))
                    .unwrap_or("turn failed");
                out.push(AgentUpdate::Error(msg.to_string()));
            }
            out.push(AgentUpdate::Idle);
        }
        // The account window currently binding this session. One window per
        // event, named by `rateLimitType`; utilization is a 0–100 percent.
        //
        // The CLI's `rateLimitType` enum is
        // `five_hour | seven_day | seven_day_opus | seven_day_sonnet
        //  | seven_day_overage_included | overage`. We bucket it three ways:
        //   - `five_hour`      → the 5h window
        //   - any `seven_day*` → the weekly window
        //   - `overage`        → the monthly overage/credit window
        // Routing by the exact type matters: an `overage` event must NOT land
        // in the 5h field — the previous `starts_with("seven_day")` default did
        // exactly that, corrupting the 5h gauge — and the monthly window needs
        // its own bucket.
        "rate_limit_event" => {
            let info = value.get("rate_limit_info").unwrap_or(&Value::Null);
            let pct = info.get("utilization").and_then(Value::as_f64);
            let resets = info.get("resetsAt").and_then(Value::as_i64);
            let kind = info.get("rateLimitType").and_then(Value::as_str);
            if pct.is_some() || resets.is_some() {
                let is_seven_day = kind.is_some_and(|t| t.starts_with("seven_day"));
                let is_overage = kind == Some("overage");
                let bucket = |on: bool| if on { (pct, resets) } else { (None, None) };
                let (five_hour_pct, five_hour_resets_at) = bucket(!is_seven_day && !is_overage);
                let (seven_day_pct, seven_day_resets_at) = bucket(is_seven_day);
                let (monthly_pct, monthly_resets_at) = bucket(is_overage);
                // The event names the window but never its length, so stamp the
                // length the name defines, and only for the bucket this event
                // fills. The other buckets carry no reading here.
                let mins = |on: bool, m: u64| on.then_some(m);
                out.push(AgentUpdate::RateLimits {
                    five_hour_pct,
                    five_hour_resets_at,
                    five_hour_window_minutes: mins(
                        !is_seven_day && !is_overage,
                        CLAUDE_FIVE_HOUR_WINDOW_MINUTES,
                    ),
                    seven_day_pct,
                    seven_day_resets_at,
                    seven_day_window_minutes: mins(is_seven_day, CLAUDE_SEVEN_DAY_WINDOW_MINUTES),
                    monthly_pct,
                    monthly_resets_at,
                    // A calendar month has no fixed length; leave it unreported.
                    monthly_window_minutes: None,
                });
            }
            // Status (distinct from utilization): a warning fires only when a
            // window crosses its threshold, so it's our main "approaching limit"
            // signal. Emitted on every event so a warning clears when the account
            // is comfortable again. `out_of_credits` marks a disabled overage.
            let status = info.get("status").and_then(Value::as_str);
            let warning =
                (status == Some("allowed_warning")).then(|| rate_limit_warning(kind, pct));
            let out_of_credits = info
                .get("overageDisabledReason")
                .and_then(Value::as_str)
                .map(|r| r == "out_of_credits");
            out.push(AgentUpdate::RateLimitStatus {
                warning,
                out_of_credits,
            });
        }
        _ => {}
    }
    out
}

/// If `value` is a `system/background_tasks_changed` frame, report whether any
/// The `task_type` values that are ANOTHER AGENT doing the parent's work, and
/// so must hold the parent's turn busy rather than letting its `result` idle
/// the session mid-subagent.
///
/// Enumerated from the Claude Code 2.1.237 bundle, whose full task-type
/// vocabulary is `local_agent`, `in_process_teammate`, `remote_agent`,
/// `local_bash` and `local_workflow`:
/// * `local_agent` — the async Agent/Task tool.
/// * `in_process_teammate` — the teammate/team feature (it sits beside
///   `leadAgentId` / `dynamicTeamContext` / `getConcurrentSubagents` in the
///   bundle). A teammate is a subagent by another name.
/// * `remote_agent` — cloud agents, including `/code-review ultra`
///   (`task_remote_agent` / `task_remote_agent_failed` telemetry). The parent
///   is waiting on it exactly as it waits on a local subagent.
///
/// See [`background_tasks_changed`] for why the rest are deliberately absent.
const AGENT_TASK_TYPES: [&str; 3] = ["local_agent", "in_process_teammate", "remote_agent"];

/// background task is currently running; `None` for every other frame.
///
/// Parse a `background_tasks_changed` frame into `(holds_busy, live_count)`.
/// The CLI emits the full *live* task set on each change (verified against a
/// CLI 2.1.204 stream capture).
///
/// Only tasks that are ANOTHER AGENT mean "this agent is still working":
/// their output lands back in this conversation, so idling on the dispatch
/// turn's `result` would show idle mid-subagent. That set is
/// [`AGENT_TASK_TYPES`], and it is deliberately not just `local_agent` —
/// scoping it to that one spelling was itself a false-idle bug, because a
/// parent waiting on a teammate or a cloud agent read as done.
///
/// `local_bash` (a `run_in_background` shell: a dev server, a watcher, an
/// agent-authored poll loop) stays ambient on purpose: treating it as busy
/// latched sessions "responding" FOREVER once a shell outlived its turn
/// (observed live — a poll loop grepping the wrong file held a session busy
/// for hours after its last turn ended). `local_workflow` stays ambient too,
/// for a weaker reason: a Workflow run IS agent work, but it can be paused or
/// abandoned mid-run, which is the same latch shape, and the desktop already
/// keeps it honest out of band through the workflow watcher
/// (`session.workflows` → `sessionHasBackgroundWork`).
///
/// Unknown/future types default to ambient, and that default is load-bearing:
/// a wrong busy is a permanent lie, a wrong idle self-heals on the next frame.
/// Ambient tasks still ride the wire as `background_tasks` so clients can
/// badge them without the mode lying.
/// What the model reads when the user denies a tool: their note when they
/// gave one, so it can change course instead of guessing why.
fn deny_message(reason: Option<String>) -> String {
    match reason {
        Some(reason) => format!("The user denied this tool use and said: {reason}"),
        None => "The user denied this tool use.".into(),
    }
}

fn background_tasks_changed(value: &Value) -> Option<(bool, u32)> {
    if value.get("type").and_then(Value::as_str) != Some("system")
        || value.get("subtype").and_then(Value::as_str) != Some("background_tasks_changed")
    {
        return None;
    }
    let tasks = value.get("tasks").and_then(Value::as_array);
    let live = tasks.map_or(0, |t| t.len()) as u32;
    let busy = tasks.is_some_and(|t| {
        t.iter().any(|task| {
            task.get("task_type")
                .and_then(Value::as_str)
                .is_some_and(|ty| AGENT_TASK_TYPES.contains(&ty))
        })
    });
    Some((busy, live))
}

/// Whether a `result` frame is an interrupt or a fatal error — those always
/// idle (and abandon any running background task), never held busy. A plain
/// user-Esc reports `aborted_streaming`; genuine failures set `is_error`.
fn result_is_abort_or_error(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some("result")
        && (value.get("terminal_reason").and_then(Value::as_str) == Some("aborted_streaming")
            || value
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false))
}

/// Extract the session's capabilities from the stream `system/init` frame.
/// Counts are array lengths; missing keys read as 0 / `None`.
fn capabilities_from_init(v: &Value) -> Capabilities {
    // Count array items or object keys — the CLI shapes some of these as lists
    // (skills, memory_paths) and others as name-keyed maps (agents, mcp_servers).
    let len = |key: &str| match v.get(key) {
        Some(Value::Array(a)) => a.len() as u32,
        Some(Value::Object(o)) => o.len() as u32,
        _ => 0,
    };
    // `fast_mode_state` shape isn't guaranteed — accept a bool, a known string,
    // or an object carrying an enabled/active flag.
    let fast_mode = match v.get("fast_mode_state") {
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::String(s)) => Some(matches!(s.as_str(), "on" | "enabled" | "active")),
        Some(Value::Object(o)) => o
            .get("enabled")
            .or_else(|| o.get("active"))
            .and_then(Value::as_bool),
        _ => None,
    };
    Capabilities {
        fast_mode,
        output_style: v
            .get("output_style")
            .and_then(Value::as_str)
            .map(str::to_owned),
        api_key_source: v
            .get("apiKeySource")
            .and_then(Value::as_str)
            .map(str::to_owned),
        mcp_servers: len("mcp_servers"),
        skills: len("skills"),
        plugins: len("plugins"),
        agents: len("agents"),
        memory_files: len("memory_paths"),
        inventory: Some(inventory_from_init(v)),
    }
}

/// Itemize the init frame into a [`ContextInventory`] — names only, no disk
/// access (that's [`enrich_inventory`]'s job). Tolerant of both wire shapes the
/// CLI has used: string lists vs `{name, …}` object lists vs name-keyed maps.
fn inventory_from_init(v: &Value) -> ContextInventory {
    // A list of items that are either plain strings or objects with a `name`.
    fn named_items(v: Option<&Value>) -> Vec<ContextItem> {
        match v {
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(|e| match e {
                    Value::String(s) => Some(ContextItem {
                        name: s.clone(),
                        ..Default::default()
                    }),
                    Value::Object(o) => Some(ContextItem {
                        name: o.get("name").and_then(Value::as_str)?.to_owned(),
                        path: o.get("path").and_then(Value::as_str).map(str::to_owned),
                        status: o.get("status").and_then(Value::as_str).map(str::to_owned),
                        source: o.get("source").and_then(Value::as_str).map(str::to_owned),
                        ..Default::default()
                    }),
                    _ => None,
                })
                .collect(),
            // Name-keyed map (older frames shape mcp_servers/agents this way).
            Some(Value::Object(o)) => o
                .keys()
                .map(|name| ContextItem {
                    name: name.clone(),
                    ..Default::default()
                })
                .collect(),
            _ => Vec::new(),
        }
    }
    fn names(v: Option<&Value>) -> Vec<String> {
        match v {
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        }
    }
    // `memory_paths` is a kind→path map ({"auto": "/…/memory/"}) or a plain
    // list of paths. Either way each entry is one item whose `path` enrichment
    // later expands into the actual files.
    let memory_files = match v.get("memory_paths") {
        Some(Value::Object(o)) => o
            .iter()
            .filter_map(|(kind, path)| {
                Some(ContextItem {
                    name: kind.clone(),
                    path: Some(path.as_str()?.to_owned()),
                    ..Default::default()
                })
            })
            .collect(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .map(|p| ContextItem {
                name: p.rsplit('/').next().unwrap_or(p).to_owned(),
                path: Some(p.to_owned()),
                ..Default::default()
            })
            .collect(),
        _ => Vec::new(),
    };
    ContextInventory {
        mcp_servers: named_items(v.get("mcp_servers")),
        skills: named_items(v.get("skills")),
        agents: named_items(v.get("agents")),
        plugins: named_items(v.get("plugins")),
        memory_files,
        tools: names(v.get("tools")),
        slash_commands: names(v.get("slash_commands")),
        claude_code_version: v
            .get("claude_code_version")
            .and_then(Value::as_str)
            .map(str::to_owned),
    }
}

/// Size a context item's backing file: bytes from disk, tokens estimated at
/// ~4 chars per token (the ballpark Claude Code itself uses for prose).
fn size_item(item: &mut ContextItem, path: &std::path::Path) {
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.is_file() {
            item.path = Some(path.to_string_lossy().into_owned());
            item.bytes = Some(meta.len());
            item.est_tokens = Some(meta.len().div_ceil(4));
        }
    }
}

/// The origin stamped on a skill or agent that resolves to no file anywhere.
/// The CLI ships a set of both compiled into its own binary — `skills` on a
/// live init frame lists deep-research, dataviz, verify, debug, run, … and
/// `agents` lists Explore, general-purpose, Plan — none of which exist on disk.
/// "No file" is the correct answer for those, not a lookup failure, and only a
/// label tells the two apart in the pane.
const BUILTIN_SOURCE: &str = "built-in";

/// One directory a Claude asset can live under, with the origin label stamped
/// onto whatever resolves inside it. A root is either `.claude`-shaped (the
/// project's or the user's) or a plugin directory; both lay out their assets as
/// `skills/<name>/SKILL.md`, `agents/<name>.md` and `commands/<name>.md`.
struct AssetRoot {
    label: String,
    dir: std::path::PathBuf,
}

/// How many plugin directories we're willing to scan for. Enumerating plugins
/// is a directory walk on every init frame, and a marketplace clone is
/// caller-controlled in size.
const MAX_PLUGIN_ROOTS: usize = 200;

/// Every root a skill or agent may live under, in PRECEDENCE order — the
/// project's own `.claude`, then the user's, then plugins. First match wins,
/// which is the order Claude Code resolves a name in.
///
/// The plugin roots are the leg that was missing: the frame's own `plugins`
/// list only carries the INSTALLED ones, while a marketplace's plugins are
/// active (and reported in `skills`) straight out of the marketplace clone —
/// `code-review` is reported as a skill and lives at
/// `plugins/marketplaces/<mp>/plugins/code-review/commands/code-review.md`.
fn asset_roots(inv: &ContextInventory, cwd: Option<&str>) -> Vec<AssetRoot> {
    let mut roots: Vec<AssetRoot> = Vec::new();
    if let Some(cwd) = cwd {
        roots.push(AssetRoot {
            label: "project".to_string(),
            dir: std::path::Path::new(cwd).join(".claude"),
        });
    }
    for user in user_claude_dirs() {
        roots.push(AssetRoot {
            label: "user".to_string(),
            dir: user,
        });
    }

    // Plugins the frame already told us about, path included.
    for plugin in &inv.plugins {
        if let Some(path) = plugin.path.as_deref() {
            roots.push(AssetRoot {
                label: plugin.name.clone(),
                dir: std::path::PathBuf::from(path),
            });
        }
    }

    // …plus the ones on disk it didn't. `cache/<marketplace>/<plugin>/<version>`
    // for installed plugins, `marketplaces/<mp>/plugins/<plugin>` for the clone.
    // (label, dir) pairs, collected before they touch `roots` so the dedupe can
    // see the roots already there.
    let mut discovered: Vec<(String, std::path::PathBuf)> = Vec::new();
    for user in user_claude_dirs() {
        let plugins = user.join("plugins");
        for marketplace in read_dirs(&plugins.join("cache")) {
            for plugin in read_dirs(&marketplace) {
                let label = dir_name(&plugin);
                // The VERSION directory is the plugin root, not the plugin
                // directory: `cache/<marketplace>/<plugin>/<version>/skills/…`.
                for version in read_dirs(&plugin) {
                    discovered.push((label.clone(), version));
                }
            }
        }
        for marketplace in read_dirs(&plugins.join("marketplaces")) {
            for plugin in read_dirs(&marketplace.join("plugins")) {
                discovered.push((dir_name(&plugin), plugin));
            }
        }
    }
    for (label, dir) in discovered {
        if roots.len() >= MAX_PLUGIN_ROOTS {
            break;
        }
        if label.is_empty() || roots.iter().any(|r| r.dir == dir) {
            continue;
        }
        roots.push(AssetRoot { label, dir });
    }
    roots
}

/// A directory's own name, or "" when it has none (a root path).
fn dir_name(dir: &std::path::Path) -> String {
    dir.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Claude Code's own config roots, where the user's skills, agents and plugins
/// live. `CLAUDE_CONFIG_DIR` relocates it and the CLI honours that, so an
/// install setting it would otherwise resolve none of the user's assets and
/// report every one of them as "built-in".
///
/// BOTH are returned, not one: a Claude *profile* sets `CLAUDE_CONFIG_DIR` per
/// spawn (claudeSpawn.ts / managedSpawn.ts), and that per-session value is not
/// in this daemon's own environment. Trying the default `~/.claude` as well
/// costs one stat and is the difference between resolving a profile user's
/// skills and labelling all of them built-in. Precedence still favours the
/// explicit override. Mirrors `userClaudeDir` in libraryService.ts, which runs
/// in the desktop main process and reads only its own env for the same reason.
fn user_claude_dirs() -> Vec<std::path::PathBuf> {
    let mut out: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(dir) = std::env::var("CLAUDE_CONFIG_DIR") {
        if !dir.trim().is_empty() {
            out.push(std::path::PathBuf::from(dir.trim()));
        }
    }
    if let Some(home) = directories::BaseDirs::new().map(|b| b.home_dir().join(".claude")) {
        if !out.contains(&home) {
            out.push(home);
        }
    }
    out
}

/// Immediate subdirectories of `dir`, sorted for a stable precedence order.
/// Missing/unreadable directories read as empty — this whole pass is
/// best-effort.
fn read_dirs(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    out.sort();
    out
}

/// Resolve one named asset to its file, returning the origin label of the root
/// it was found under. `candidates` are tried in order within each root before
/// moving to the next root, so a project's own copy always beats a plugin's.
fn resolve_asset(
    roots: &[AssetRoot],
    candidates: &[std::path::PathBuf],
) -> Option<(std::path::PathBuf, String)> {
    for root in roots {
        for rel in candidates {
            let full = root.dir.join(rel);
            if full.is_file() {
                return Some((full, root.label.clone()));
            }
        }
    }
    None
}

/// How much of a `description:` we keep. These ride the statusLine frame to
/// every client on every tick, and a skill's description is a model-facing
/// trigger list that runs to several hundred words; the pane renders one line.
const MAX_DESCRIPTION_CHARS: usize = 300;

/// Pull `description:` out of a markdown file's YAML frontmatter. Handles both
/// shapes Claude Code writes: a scalar on one line, and a `>`/`|` block whose
/// indented continuation lines fold into one. Deliberately not a YAML parse —
/// this frontmatter is flat, and a malformed file should cost a description,
/// not the inventory.
fn frontmatter_description(path: &std::path::Path) -> Option<String> {
    // Frontmatter is at the top; a skill can carry a large body (and bundled
    // references) that there is no reason to read.
    const MAX_FRONTMATTER_BYTES: usize = 16 * 1024;
    let bytes = std::fs::read(path).ok()?;
    let head = &bytes[..bytes.len().min(MAX_FRONTMATTER_BYTES)];
    let text = String::from_utf8_lossy(head);
    let mut lines = text.lines();
    if lines.next()?.trim_end() != "---" {
        return None;
    }
    while let Some(line) = lines.next() {
        if line.trim_end() == "---" {
            return None; // frontmatter ended without one
        }
        let Some(rest) = line.strip_prefix("description:") else {
            continue;
        };
        let rest = rest.trim();
        // A block scalar (`>`, `|`, `>-`, `|2`, …): the value is the indented
        // lines that follow, folded into one.
        if rest.is_empty() || rest.starts_with('>') || rest.starts_with('|') {
            let mut parts: Vec<&str> = Vec::new();
            for cont in lines {
                if cont.trim().is_empty() {
                    continue;
                }
                if !cont.starts_with(' ') && !cont.starts_with('\t') {
                    break; // back to column 0 — the next key, or the closing ---
                }
                parts.push(cont.trim());
            }
            return clamp_description(&parts.join(" "));
        }
        let unquoted = rest
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| rest.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(rest);
        return clamp_description(unquoted);
    }
    None
}

/// Trim, drop empties, and cut to [`MAX_DESCRIPTION_CHARS`] on a CHAR boundary
/// (a byte slice would panic mid-UTF-8 on the first non-ASCII description).
fn clamp_description(s: &str) -> Option<String> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if s.chars().count() <= MAX_DESCRIPTION_CHARS {
        return Some(s.to_string());
    }
    let cut: String = s.chars().take(MAX_DESCRIPTION_CHARS).collect();
    Some(format!("{}…", cut.trim_end()))
}

/// Best-effort disk enrichment of an inventory: resolve skills/agents to their
/// file in whichever root owns them (project, user, or a plugin), expand memory
/// directories into the files inside them, and stamp `source`, `description`,
/// `bytes` and `est_tokens` on everything file-backed. Runs once per init frame.
/// Anything that resolves nowhere keeps its name and is labelled
/// [`BUILTIN_SOURCE`], because that is what it is.
fn enrich_inventory(caps: &mut Capabilities, cwd: Option<&str>) {
    let Some(inv) = caps.inventory.as_mut() else {
        return;
    };
    let roots = asset_roots(inv, cwd);

    // Skills live at <root>/skills/<name>/SKILL.md — except a plugin's slash
    // command, which the frame also reports in `skills` (verified live) and
    // which lives at <root>/commands/<name>.md.
    for skill in &mut inv.skills {
        if skill.path.is_some() {
            continue;
        }
        let candidates = [
            std::path::Path::new("skills")
                .join(&skill.name)
                .join("SKILL.md"),
            std::path::Path::new("commands").join(format!("{}.md", skill.name)),
        ];
        match resolve_asset(&roots, &candidates) {
            Some((path, label)) => {
                size_item(skill, &path);
                skill.source.get_or_insert(label);
                skill.description = frontmatter_description(&path);
            }
            None => {
                skill
                    .source
                    .get_or_insert_with(|| BUILTIN_SOURCE.to_string());
            }
        }
    }
    for agent in &mut inv.agents {
        if agent.path.is_some() {
            continue;
        }
        let candidates = [std::path::Path::new("agents").join(format!("{}.md", agent.name))];
        match resolve_asset(&roots, &candidates) {
            Some((path, label)) => {
                size_item(agent, &path);
                agent.source.get_or_insert(label);
                agent.description = frontmatter_description(&path);
            }
            None => {
                agent
                    .source
                    .get_or_insert_with(|| BUILTIN_SOURCE.to_string());
            }
        }
    }

    // Memory entries are usually directories — expand each into the files
    // inside (two levels deep, capped) so the pane can show real files.
    const MAX_MEMORY_FILES: usize = 100;
    let mut expanded: Vec<ContextItem> = Vec::new();
    for entry in inv.memory_files.drain(..) {
        let Some(path) = entry.path.as_deref() else {
            expanded.push(entry);
            continue;
        };
        let path = std::path::Path::new(path);
        if path.is_file() {
            let mut item = entry.clone();
            size_item(&mut item, path);
            expanded.push(item);
            continue;
        }
        if !path.is_dir() {
            expanded.push(entry);
            continue;
        }
        let mut files = list_files(path, 2, MAX_MEMORY_FILES);
        files.sort();
        if files.is_empty() {
            expanded.push(entry.clone()); // keep the bare dir so the count stays honest
            continue;
        }
        for file in files {
            let name = file
                .strip_prefix(path)
                .unwrap_or(&file)
                .to_string_lossy()
                .into_owned();
            let mut item = ContextItem {
                name,
                source: Some(entry.name.clone()),
                ..Default::default()
            };
            size_item(&mut item, &file);
            expanded.push(item);
        }
    }
    inv.memory_files = expanded;
}

/// Regular files under `dir`, up to `depth` levels deep, capped at `max`.
fn list_files(dir: &std::path::Path, depth: usize, max: usize) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        if out.len() >= max {
            break;
        }
        let path = entry.path();
        if path.is_file() {
            out.push(path);
        } else if depth > 0 && path.is_dir() {
            let remaining = max - out.len();
            out.extend(list_files(&path, depth - 1, remaining));
        }
    }
    out
}

/// Human warning string for a window that crossed its threshold, mirroring the
/// CLI's own "You're close to your …" phrasing.
fn rate_limit_warning(kind: Option<&str>, pct: Option<f64>) -> String {
    let label = match kind {
        Some("overage") => "monthly",
        Some(t) if t.starts_with("seven_day") => "7-day",
        _ => "5-hour",
    };
    match pct {
        Some(p) => format!("You're close to your {label} usage limit — {p:.0}% used"),
        None => format!("You're close to your {label} usage limit"),
    }
}

/// The session's context window out of a `result` frame's `modelUsage` map.
///
/// THE BUG THIS FIXES: this used to be `.max()` across every entry. `modelUsage`
/// is keyed by model id and holds one entry PER MODEL that ran during the turn —
/// the main thread's plus every sub-agent's — so a 200k session that delegated
/// to a sub-agent on a 1M model adopted 1M as its own window, and every gauge
/// then read the parent as 5× emptier than it was. On the one path where we
/// have real provider truth, `max` turned it into a wrong-in-the-generous
/// direction guess. It is also the LIMIT half of a token-side absurdity: clients
/// that have no direct token count derive one as `pct × window`, so an inflated
/// window inflates the reported TOKENS by the same factor.
///
/// The main model's own entry wins. Failing that, a single-entry map is
/// unambiguous and is used. Anything else is `None` — with several models in
/// play and no way to say which is ours, "we do not know" is the honest answer
/// and the meter hides rather than picking a favourite.
fn context_window_from_model_usage(
    model_usage: Option<&Value>,
    model: Option<&str>,
) -> Option<u64> {
    let mu = model_usage?.as_object()?;
    let window_of = |v: &Value| v.get("contextWindow").and_then(Value::as_u64);
    if let Some(entry) = model.and_then(|m| mu.get(m)) {
        return window_of(entry);
    }
    if mu.len() == 1 {
        return mu.values().next().and_then(window_of);
    }
    None
}

fn usage_model(model: &str) -> AgentUpdate {
    AgentUpdate::Usage {
        model: Some(model.to_string()),
        input_tokens: None,
        output_tokens: None,
        cached_input_tokens: None,
        cost_usd: None,
        context_tokens: None,
        context_window: None,
    }
}

/// Context occupancy from an assistant message's `usage`: the request's INPUT
/// side only (fresh + cached input) — the same definition Claude Code's own
/// /context uses and the transcript-derived calc in session/usage.rs applies.
/// Output tokens are deliberately excluded: they only join the window as next
/// turn's input, and counting them here made the stream gauge read higher than
/// the PTY statusline for the same session.
fn context_tokens_from(usage: Option<&Value>) -> Option<u64> {
    let u = usage?;
    let get = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
    let total =
        get("input_tokens") + get("cache_read_input_tokens") + get("cache_creation_input_tokens");
    (total > 0).then_some(total)
}

// ── Control protocol ─────────────────────────────────────────────────────────

/// What a parked control request is: it picks the card and the answer.
#[derive(Debug)]
enum ParkedKind {
    /// A `can_use_tool` permission request: answered by `/approve`.
    Approval,
    /// `can_use_tool` for AskUserQuestion: answered by `/answer` as an
    /// `allow` whose `updatedInput` carries the chosen `answers`.
    Question,
    /// An MCP elicitation (`control_request {subtype:"elicitation"}`) on the
    /// question card: answered by `/answer` as `{action, content}`.
    Elicitation(ElicitationForm),
}

/// A control request the CLI is blocked on while the user decides. ONE FIFO
/// holds approvals, questions and elicitations, as the CLI's own UI queues
/// its dialogs: the store's pending slot is a single card, so only the head
/// is ever shown, an answer applies only to the head (and only when it names
/// the head's `pending_id`, if it names one), and nothing is answered
/// behind the user's back — answering the head surfaces the next.
#[derive(Debug)]
struct ParkedCanUse {
    request_id: Value,
    /// The tool's input (an allow must echo `updatedInput`; an
    /// AskUserQuestion answer is the input plus the chosen `answers`).
    input: Value,
    /// The card shown while this request is the head. Its `raw.pending_id`
    /// is [`pending_id`] of `request_id`.
    card: Pending,
    kind: ParkedKind,
}

impl ParkedCanUse {
    fn raw(&self) -> &Value {
        match &self.card {
            Pending::Approval { raw, .. } | Pending::Question { raw, .. } => raw,
        }
    }
}

/// The card id clients echo back (`requestId` on `/approve` and `/answer`):
/// the CLI's control `request_id` as a string.
fn pending_id(request_id: &Value) -> String {
    request_id
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| request_id.to_string())
}

/// What we're waiting on for a control request *we* sent to the CLI.
#[derive(Debug)]
enum PendingControl {
    Initialize(std::time::Instant),
    Interrupt,
    SetModel {
        model: String,
        ack: Option<SwitchAck>,
    },
    /// `apply_flag_settings {effortLevel}` — the live effort switch.
    SetEffort {
        effort: String,
        ack: Option<SwitchAck>,
    },
    SetPermissionMode(ManagedPermissionSwitch),
    /// `stop_task` — the CLI's own per-task stop (the control its task UI's
    /// `x` sends). Verified on CLI 2.1.286: the task's `task_updated
    /// {status: killed}` + `task_notification {status: stopped}` land before
    /// the empty success response.
    StopTask(ManagedTaskStop),
    /// `rewind_files` — answered with the CLI's `RewindFilesResult`, or its
    /// error (observed live on CLI 2.1.299: a dry run with no checkpoint is a
    /// SUCCESS `{canRewind: false, error}`, a real one is a control error).
    RewindFiles(tokio::sync::oneshot::Sender<Result<Value, String>>),
}

/// `{"type":"control_response","response":{"subtype":"success","request_id":…,
/// "response":{…}}}` — the answer shape the CLI expects for its
/// `control_request`s (verified on the wire).
fn control_success(request_id: &Value, response: Value) -> Value {
    json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": request_id, "response": response }
    })
}

fn control_error(request_id: &Value, error: &str) -> Value {
    json!({
        "type": "control_response",
        "response": { "subtype": "error", "request_id": request_id, "error": error }
    })
}

/// Answer a parked `AskUserQuestion` the way the CLI's own picker does
/// (verified: allow with `updatedInput = {…input, answers: {question →
/// chosen label}}` yields the `Your questions have been answered: …`
/// tool_result). Numeric answers are 1-indexed option picks (mapped to the
/// option's label); anything else passes through as free text — the tool
/// accepts custom answers ("Other").
fn answered_input(input: &Value, ans: &ManagedAnswer) -> Value {
    let questions = input
        .get("questions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // Numeric-guess resolution: a 1-indexed option number maps to its label;
    // anything else passes through as free text. This is the legacy behavior
    // the TUI and older clients depend on (they only send bare `answers`).
    let resolve = |q: &Value, raw: &str| -> String {
        if let Ok(n) = raw.trim().parse::<usize>() {
            if let Some(label) = q
                .get("options")
                .and_then(Value::as_array)
                .filter(|opts| n >= 1 && n <= opts.len())
                .and_then(|opts| opts[n - 1].get("label"))
                .and_then(Value::as_str)
            {
                return label.to_string();
            }
        }
        raw.to_string()
    };
    let mut answers = serde_json::Map::new();
    let mut record = |q: &Value, value: String| {
        if let Some(question) = q.get("question").and_then(Value::as_str) {
            answers.insert(question.to_string(), Value::String(value));
        }
    };
    if let Some(list) = &ans.answers {
        // When the client tags each answer's kind (index-aligned with
        // `answers`), honor it exactly: `"text"` is a literal free-text answer
        // that must NOT be numerically remapped even if it parses as an option
        // index (e.g. a user literally typing "3"); `"option"` keeps the
        // digit→label mapping. A missing/short/empty kinds array falls back to
        // the numeric-guess heuristic per entry, so bare `answers` from the TUI
        // behave exactly as before.
        let kinds = ans.answer_kinds.as_ref();
        for (i, (q, raw)) in questions.iter().zip(list).enumerate() {
            let value = match kinds.and_then(|k| k.get(i)).map(String::as_str) {
                Some("text") => raw.clone(),
                _ => resolve(q, raw),
            };
            record(q, value);
        }
    } else if let Some(first) = questions.first() {
        // Single-question fast-path keeps distinct `option`/`text` fields, so
        // it never needs kind tags.
        if let Some(opt) = ans.option {
            let s = opt.to_string();
            record(first, resolve(first, &s));
        } else if let Some(text) = &ans.text {
            record(first, resolve(first, text));
        }
    }
    let mut out = input.clone();
    out["answers"] = Value::Object(answers);
    out
}

/// The questions inside an AskUserQuestion input, parsed with the same serde
/// shape the hook path uses (`SessionState::apply`), so both transports
/// surface an identical `Pending::Question`.
fn questions_from(input: &Value) -> Vec<PendingQuestion> {
    input
        .get("questions")
        .cloned()
        .and_then(|v| serde_json::from_value::<Vec<PendingQuestion>>(v).ok())
        .unwrap_or_default()
}

/// A `Pending::Approval` raw payload in the same shape hook approvals carry
/// (`tool_name` / `tool_input` / …) so the GUI's existing approval card
/// renders stream approvals identically, plus the card id (`pending_id`) and
/// the "Always allow" choices (`always_options`, see [`always_options`]).
fn approval_raw(request: &Value, pending_id: &str) -> Value {
    json!({
        "tool_name": request.get("tool_name").cloned().unwrap_or(Value::Null),
        "tool_input": request.get("input").cloned().unwrap_or(Value::Null),
        "tool_use_id": request.get("tool_use_id").cloned().unwrap_or(Value::Null),
        "description": request.get("description").cloned().unwrap_or(Value::Null),
        "permission_suggestions": request.get("permission_suggestions").cloned().unwrap_or(Value::Null),
        "suppress_always_allow_rule": request.get("suppress_always_allow_rule").cloned().unwrap_or(Value::Null),
        "pending_id": pending_id,
        "always_options": always_options(request, pending_id),
    })
}

/// The `permission_suggestions` (CLI `PermissionUpdate`s) an "Always allow"
/// may offer, each rewritten to `destination:"session"` so it never writes a
/// settings file behind the user's back. An allow-list:
///
/// * `addRules` with `behavior:"allow"` and at least one rule;
/// * `setMode` to `acceptEdits` only — never `auto`, `dontAsk`,
///   `bypassPermissions` or `plan`;
/// * `addDirectories` with at least one directory.
///
/// `replaceRules` is dropped (it can wipe earlier session grants under an
/// innocent "Always allow X" label), as are removals and deny/ask rules. A
/// request flagged `suppress_always_allow_rule` (the CLI: "hosts … should
/// omit any persistent-rule affordance") offers nothing.
fn session_permission_updates(request: &Value) -> Vec<Value> {
    if request
        .get("suppress_always_allow_rule")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return Vec::new();
    }
    request
        .get("permission_suggestions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|u| match u.get("type").and_then(Value::as_str) {
            Some("addRules") => {
                u.get("behavior").and_then(Value::as_str) == Some("allow")
                    && u.get("rules")
                        .and_then(Value::as_array)
                        .is_some_and(|r| !r.is_empty())
            }
            Some("setMode") => u.get("mode").and_then(Value::as_str) == Some("acceptEdits"),
            Some("addDirectories") => u
                .get("directories")
                .and_then(Value::as_array)
                .is_some_and(|d| !d.is_empty()),
            _ => false,
        })
        .map(|u| {
            let mut u = u.clone();
            u["destination"] = json!("session");
            u
        })
        .collect()
}

/// The card's "Always allow" choices: one `{id, label, scope:"session",
/// kind}` per [`session_permission_updates`] entry, index-aligned with it.
/// `id` is `<pending_id>:<index>` — unique to this request, so a stale card
/// can never name another request's option. `kind` is the update's `type`.
fn always_options(request: &Value, pending_id: &str) -> Value {
    let options: Vec<Value> = session_permission_updates(request)
        .iter()
        .enumerate()
        .map(|(i, u)| {
            let kind = u.get("type").and_then(Value::as_str).unwrap_or("");
            let label = match kind {
                "setMode" => "Allow all edits this session".to_string(),
                "addDirectories" => format!(
                    "Always allow access to {} this session",
                    u["directories"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                _ => format!(
                    "Always allow {} this session",
                    u["rules"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|r| {
                            let tool = r.get("toolName").and_then(Value::as_str)?;
                            Some(match r.get("ruleContent").and_then(Value::as_str) {
                                Some(content) if !content.is_empty() => {
                                    format!("{tool}({content})")
                                }
                                _ => tool.to_string(),
                            })
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            };
            json!({ "id": format!("{pending_id}:{i}"), "label": label, "scope": "session", "kind": kind })
        })
        .collect();
    Value::Array(options)
}

/// The `can_use_tool` answer for the parked approval at the queue head, or
/// `None` when the decision names an always option this card does not offer
/// (a stale card — the decision is dropped, never widened or narrowed).
///
/// A plain yes (including the legacy `decision:"always"`) is a plain allow.
/// An always option adds exactly that ONE session-scoped update as
/// `updatedPermissions` and classifies the decision `user_permanent` (the
/// CLI's telemetry vocabulary for an always-allow).
fn approval_response(parked: &ParkedCanUse, decision: &ManagedDecision) -> Option<Value> {
    if !decision.approve {
        return Some(
            json!({ "behavior": "deny", "message": deny_message(decision.note.clone()), "interrupt": false }),
        );
    }
    let mut response = json!({ "behavior": "allow", "updatedInput": parked.input });
    if let Some(option) = &decision.always_option {
        let raw = parked.raw();
        let index = raw["always_options"]
            .as_array()?
            .iter()
            .position(|o| o.get("id").and_then(Value::as_str) == Some(option.as_str()))?;
        let request = json!({
            "permission_suggestions": raw["permission_suggestions"],
            "suppress_always_allow_rule": raw["suppress_always_allow_rule"],
        });
        let update = session_permission_updates(&request)
            .into_iter()
            .nth(index)?;
        response["updatedPermissions"] = json!([update]);
        response["decisionClassification"] = json!("user_permanent");
    }
    Some(response)
}

/// Show the queue head as the session's card, or — when nothing is parked —
/// release the card (the turn resumes).
fn surface_head(
    store: &SessionStore,
    session_id: &str,
    cur_mode: &mut SessionMode,
    parked: &VecDeque<ParkedCanUse>,
) {
    match parked.front() {
        Some(head) => {
            let mode = match head.card {
                Pending::Approval { .. } => SessionMode::Approval,
                Pending::Question { .. } => SessionMode::Question,
            };
            set_mode(
                store,
                session_id,
                mode,
                PendingWrite::Park(PendingOwner::Primary, head.card.clone()),
                cur_mode,
            );
        }
        None => set_mode(
            store,
            session_id,
            SessionMode::Responding,
            PendingWrite::Resolve(PendingOwner::Primary),
            cur_mode,
        ),
    }
}

/// Queue a control request; it is shown at once only when it is the head.
fn park(
    store: &SessionStore,
    session_id: &str,
    cur_mode: &mut SessionMode,
    parked: &mut VecDeque<ParkedCanUse>,
    request: ParkedCanUse,
) {
    parked.push_back(request);
    if parked.len() == 1 {
        surface_head(store, session_id, cur_mode, parked);
    }
}

/// Whether an answer naming `named` (a `pending_id`) may answer `head`.
fn names_head(named: Option<&str>, head: &ParkedCanUse) -> bool {
    named.is_none_or(|n| n == pending_id(&head.request_id))
}

/// Answer the head approval with the user's decision, then surface the next
/// parked request (of any kind) or release the card. A decision is dropped
/// when the head is not an approval, names another card, or names an always
/// option the head does not offer.
fn resolve_approval(
    store: &SessionStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    cur_mode: &mut SessionMode,
    parked: &mut VecDeque<ParkedCanUse>,
    decision: &ManagedDecision,
) -> bool {
    let Some(head) = parked.front() else {
        tracing::debug!(session = %session_id, "claude stream: decision with nothing parked — dropped");
        return false;
    };
    if !matches!(head.kind, ParkedKind::Approval)
        || !names_head(decision.request_id.as_deref(), head)
    {
        tracing::debug!(session = %session_id, "claude stream: decision for a card that is not the head — dropped");
        return false;
    }
    let Some(response) = approval_response(head, decision) else {
        tracing::debug!(session = %session_id, "claude stream: always option the head does not offer — dropped");
        return false;
    };
    let _ = out_tx.send(control_success(&head.request_id, response));
    parked.pop_front();
    surface_head(store, session_id, cur_mode, parked);
    true
}

/// Answer the head question / elicitation with the user's choices, then
/// surface the next parked request or release the card. Dropped when the head
/// is not a question or the answer names another card.
#[allow(clippy::too_many_arguments)]
fn resolve_question(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    parked: &mut VecDeque<ParkedCanUse>,
    ans: &ManagedAnswer,
) -> bool {
    let Some(head) = parked.front() else {
        return false;
    };
    if matches!(head.kind, ParkedKind::Approval) || !names_head(ans.request_id.as_deref(), head) {
        tracing::debug!(session = %session_id, "claude stream: answer for a card that is not the head — dropped");
        return false;
    }
    let mut notice = None;
    let response = match &head.kind {
        ParkedKind::Elicitation(form) => {
            let reply = elicitation::reply(form, ans);
            if let ElicitationReply::Invalid(why) = &reply {
                notice = Some(format!(
                    "⚠️ The answer couldn't be sent to the MCP server ({why}), so its request was declined."
                ));
            }
            reply.result()
        }
        _ => json!({ "behavior": "allow", "updatedInput": answered_input(&head.input, ans) }),
    };
    let _ = out_tx.send(control_success(&head.request_id, response));
    parked.pop_front();
    surface_head(store, session_id, cur_mode, parked);
    if let Some(notice) = notice {
        apply_updates(
            store,
            conv,
            session_id,
            vec![AgentUpdate::Notice(notice)],
            cur_mode,
            acc,
        );
    }
    true
}

/// If the user's sent text invokes a slash command the CLI reported at init
/// (`/name [args…]`), build the `SlashCommand` conversation item — the same
/// one the transcript tailer emits for the CLI's echo row (clients dedup the
/// pair). Text naming no known command is literal prose to the CLI, so it
/// stays a plain user message. Before init reports capabilities the CLI's
/// command catalog decides; with neither we can't tell, and conservatively
/// treat everything as prose.
fn slash_command_send_item(text: &str, acc: &UsageAcc) -> Option<ConversationItem> {
    let rest = text.trim().strip_prefix('/')?;
    let (name, args) = match rest.split_once(char::is_whitespace) {
        Some((n, a)) => (n, a.trim()),
        None => (rest, ""),
    };
    if name.is_empty() {
        return None;
    }
    // The init frame's names, else (before the first turn's init) the
    // command catalog's.
    let known = match acc.capabilities.as_ref().and_then(|c| c.inventory.as_ref()) {
        Some(inventory) => inventory
            .slash_commands
            .iter()
            .any(|c| c.trim_start_matches('/') == name),
        None => acc.command_catalog.iter().any(|c| c.name == name),
    };
    known.then(|| ConversationItem::SlashCommand {
        name: name.to_string(),
        args: (!args.is_empty()).then(|| args.to_string()),
        timestamp: None,
    })
}

/// Short human summary for an approval card (command text for Bash, the
/// tool's own description otherwise).
fn approval_summary(request: &Value) -> Option<String> {
    let input = request.get("input");
    input
        .and_then(|i| i.get("command"))
        .and_then(Value::as_str)
        .or_else(|| request.get("description").and_then(Value::as_str))
        .or_else(|| {
            input
                .and_then(|i| i.get("file_path"))
                .and_then(Value::as_str)
        })
        .map(str::to_owned)
}

// ── Live driver ──────────────────────────────────────────────────────────────

/// Spawn and drive a stream-transport Claude session in the background.
/// Returns immediately; the session id is already registered in `store` (with
/// `transport: Stream`) by the caller.
pub fn spawn_session(store: SessionStore, conv: ConversationStore, cfg: SpawnConfig) {
    let generation = store.claim_generation(&cfg.session_id);
    tokio::spawn(async move {
        let session_id = cfg.session_id.clone();
        let tasks = if cfg.resume.is_some() {
            seed_resumed_history(&store, &conv, &session_id).await
        } else {
            TaskFold::default()
        };
        if let Err(err) = run_session(&store, &conv, cfg, tasks).await {
            tracing::warn!(?err, session = %session_id, "claude stream session ended with error");
        }
        // Child gone → a Stopped, resumable row (same lifecycle as PTY spawns).
        // Both drops belong to this lifetime or to neither. Forgetting the
        // conversation unconditionally was the hole left beside the guarded
        // teardown: for a driver-fed provider there is no transcript to rebuild
        // from, so a superseded exit erased the successor's visible history for
        // good.
        if store.deregister_managed(&session_id, generation) {
            conv.forget(&session_id);
        }
    });
}

/// A resumed session's driver only narrates new turns, so seed the pane with
/// the prior life's history from its transcript (Codex resume does the same
/// from its rollout). Only into an empty log, so a resume within one daemon
/// life never duplicates; the tailer skips stream sessions, so nothing else
/// replays it.
///
/// Returns the prior life's task-tool state for the live fold to continue
/// (see [`crate::session::conversation::replay_transcript_plan`]) and restores
/// the row's plan from it. That part runs even when the log is already
/// populated: each driver life starts its fold empty.
async fn seed_resumed_history(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
) -> TaskFold {
    let Some(state) = store.get(session_id) else {
        return TaskFold::default();
    };
    let path = match state.transcript_path.clone() {
        Some(path) => Some(path),
        None => crate::session::claude_subagents::discover_parent(&state).await,
    };
    let Some(path) = path else {
        return TaskFold::default();
    };
    if !conv.has_conversation(session_id) {
        match crate::session::conversation::replay_transcript(&path).await {
            Ok(items) if !items.is_empty() && !conv.has_conversation(session_id) => {
                conv.push(session_id, items)
            }
            Ok(_) => {}
            Err(err) => {
                tracing::debug!(?err, session = %session_id, "resume history seed skipped")
            }
        }
    }
    match crate::session::conversation::replay_transcript_plan(&path).await {
        Ok((tasks, plan)) => {
            if let Some(plan) = plan {
                let current = store.get(session_id).and_then(|s| s.plan);
                if current.as_ref().map(|p| &p.steps) != Some(&plan.steps) {
                    store.set_plan(conv, session_id, plan);
                }
            }
            tasks
        }
        Err(err) => {
            tracing::debug!(?err, session = %session_id, "resume task seed skipped");
            TaskFold::default()
        }
    }
}

/// The exact headless argv, per the verified contract. `--verbose` is required
/// for stream-json output in print mode; `--permission-prompt-tool stdio`
/// routes approvals to us as `can_use_tool` control requests.
/// The first CLI known to accept `--thinking-display <summarized|omitted>`
/// (a hidden option; present in the 2.1.221 bundle, the oldest checked).
const THINKING_DISPLAY_MIN_VERSION: (u32, u32, u32) = (2, 1, 221);

/// `--thinking-display summarized` when the CLI is known to take it and no one
/// already chose: not the spawn's own extra args (`--thinking-display`, or
/// `--thinking disabled`), not a `showThinkingSummaries` setting. Current
/// models default to an OMITTED display, whose thinking blocks carry no text
/// (observed live on 2.1.299), so without this reasoning items never fill;
/// with it, the same CLI streams summarized `thinking_delta` text (verified
/// live, Haiku 5.5). An unknown or older version gets nothing: an unknown
/// flag would stop the CLI from starting.
fn thinking_display_args(
    version: Option<(u32, u32, u32)>,
    extra_args: &[String],
    settings_choose: bool,
) -> Vec<String> {
    let chosen = extra_args.iter().any(|a| {
        a == "--thinking-display"
            || a.starts_with("--thinking-display=")
            || a.starts_with("--thinking=disabled")
    }) || extra_args
        .windows(2)
        .any(|w| w[0] == "--thinking" && w[1] == "disabled");
    if chosen || settings_choose || version.is_none_or(|v| v < THINKING_DISPLAY_MIN_VERSION) {
        return Vec::new();
    }
    vec!["--thinking-display".into(), "summarized".into()]
}

/// Where the OS keeps Claude Code's managed (policy) settings.
fn managed_settings_path() -> std::path::PathBuf {
    if cfg!(target_os = "macos") {
        "/Library/Application Support/ClaudeCode/managed-settings.json".into()
    } else if cfg!(windows) {
        r"C:\Program Files\ClaudeCode\managed-settings.json".into()
    } else {
        "/etc/claude-code/managed-settings.json".into()
    }
}

/// Whether any settings source the CLI reads for this session sets
/// `showThinkingSummaries` (either way): the user's config root
/// (`CLAUDE_CONFIG_DIR` from the spawn env or the daemon's, else
/// `~/.claude`), the project's `.claude/settings{,.local}.json`, a
/// `--settings <file | json>` in the spawn's extra args (a profile), and the
/// OS managed-settings file.
fn settings_choose_thinking_display(
    cwd: &str,
    spawn_env: &HashMap<String, String>,
    extra_args: &[String],
) -> bool {
    let names = |v: &Value| v.get("showThinkingSummaries").is_some();
    let file_names = |path: &std::path::Path| {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .is_some_and(|v| names(&v))
    };
    let inline = extra_args
        .iter()
        .enumerate()
        .filter_map(|(i, arg)| match arg.strip_prefix("--settings=") {
            Some(value) => Some(value),
            None => (arg == "--settings")
                .then(|| extra_args.get(i + 1).map(String::as_str))
                .flatten(),
        })
        .any(|value| match serde_json::from_str::<Value>(value) {
            Ok(json) => names(&json),
            Err(_) => file_names(&std::path::Path::new(cwd).join(value)),
        });
    let root = spawn_env
        .get("CLAUDE_CONFIG_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("CLAUDE_CONFIG_DIR").map(std::path::PathBuf::from))
        .or_else(|| directories::BaseDirs::new().map(|b| b.home_dir().join(".claude")));
    let project = std::path::Path::new(cwd).join(".claude");
    inline
        || root
            .map(|r| r.join("settings.json"))
            .into_iter()
            .chain([
                project.join("settings.json"),
                project.join("settings.local.json"),
                managed_settings_path(),
            ])
            .any(|path| file_names(&path))
}

/// How long a failed version probe is trusted before the next spawn retries.
const VERSION_PROBE_RETRY: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Debug, Clone, Copy)]
enum ProbeState {
    Known(Option<(u32, u32, u32)>),
    Failed(std::time::Instant),
}

/// The CLI's `(major, minor, patch)` from `<bin> --version` (~40 ms).
///
/// Cached per resolved binary FILE `(canonical path, mtime, size)`, so an
/// update in place re-probes. A failed or timed-out probe is not cached as an
/// answer: it is retried after [`VERSION_PROBE_RETRY`]. Concurrent spawns of
/// one binary share a single probe. The probe runs in the session's own cwd
/// with the session's env (a profile's `PATH` / `CLAUDE_CONFIG_DIR` apply),
/// never in the daemon's directory. `None` when it cannot be learned.
pub(crate) async fn cli_version(
    bin: &str,
    cwd: &str,
    env: &HashMap<String, String>,
) -> Option<(u32, u32, u32)> {
    type Slot = Arc<tokio::sync::Mutex<Option<ProbeState>>>;
    static SLOTS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, Slot>>> =
        std::sync::OnceLock::new();
    let key = probe_key(bin, env);
    let slot = SLOTS
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .entry(key)
        .or_default()
        .clone();
    let mut state = slot.lock().await;
    match *state {
        Some(ProbeState::Known(version)) => return version,
        Some(ProbeState::Failed(at)) if at.elapsed() < VERSION_PROBE_RETRY => return None,
        _ => {}
    }
    let probe = async {
        let out = Command::new(bin)
            .arg("--version")
            .current_dir(cwd)
            .envs(env)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .scrub_host_authority()
            .no_console_window()
            .output()
            .await
            .ok()?;
        out.status
            .success()
            .then(|| parse_cli_version(&String::from_utf8_lossy(&out.stdout)))
            .flatten()
    };
    let version = tokio::time::timeout(std::time::Duration::from_secs(5), probe)
        .await
        .ok()
        .flatten();
    *state = Some(match version {
        Some(v) => ProbeState::Known(Some(v)),
        None => ProbeState::Failed(std::time::Instant::now()),
    });
    version
}

/// The cache key for a binary: its resolved file's canonical path, mtime and
/// size; the bare spelling when it cannot be resolved.
fn probe_key(bin: &str, env: &HashMap<String, String>) -> String {
    which_bin(bin, env)
        .and_then(|p| std::fs::canonicalize(p).ok())
        .and_then(|p| {
            let meta = std::fs::metadata(&p).ok()?;
            let mtime = meta
                .modified()
                .ok()
                .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            Some(format!("{}|{mtime}|{}", p.display(), meta.len()))
        })
        .unwrap_or_else(|| bin.to_string())
}

/// `bin` as a path: itself when it names one, else its first hit on the
/// session's `PATH` (the spawn env's, else the daemon's).
fn which_bin(bin: &str, env: &HashMap<String, String>) -> Option<std::path::PathBuf> {
    let path = std::path::Path::new(bin);
    if path.components().count() > 1 {
        return Some(path.to_path_buf());
    }
    let search = env
        .get("PATH")
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("PATH"))?;
    std::env::split_paths(&search)
        .map(|dir| dir.join(bin))
        .find(|candidate| candidate.is_file())
}

fn build_argv(cfg: &SpawnConfig) -> Vec<String> {
    let mut argv: Vec<String> = [
        "--print",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--include-partial-messages",
        "--verbose",
        "--permission-prompt-tool",
        "stdio",
        // Re-emit our user messages on stdout (`isReplay: true`, carrying the
        // uuid we stamped). The `user` arm of `translate` only reads tool
        // results, so a replayed text frame renders nothing twice; what it
        // buys is the CLI's acknowledgement of each message's uuid, the id
        // `rewind_files` takes.
        "--replay-user-messages",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    match &cfg.resume {
        // A fork resumes the prior conversation into a NEW session, which we
        // pin to our row id (`--session-id` with `--resume --fork-session`,
        // CLI ≥ 2.0.x) so hooks and the transcript filename agree with the
        // row. `--resume-session-at` keeps only the source's chain up to and
        // including that entry (print mode only, which this is).
        Some(prior) if cfg.fork_session => {
            argv.extend([
                "--resume".into(),
                prior.clone(),
                "--fork-session".into(),
                "--session-id".into(),
                cfg.session_id.clone(),
            ]);
            if let Some(at) = &cfg.resume_at {
                argv.extend(["--resume-session-at".into(), at.clone()]);
            }
        }
        // Resuming reopens the prior conversation; the CLI keeps its id.
        Some(prior) => argv.extend(["--resume".into(), prior.clone()]),
        // Fresh session: pin our row id as claude's own session id, so the
        // hook ids and the transcript filename all agree with no aliasing.
        None => argv.extend(["--session-id".into(), cfg.session_id.clone()]),
    }
    if let Some(model) = &cfg.model {
        argv.extend(["--model".into(), model.clone()]);
    }
    if let Some(effort) = &cfg.effort {
        argv.extend(["--effort".into(), effort.clone()]);
    }
    if let Some(mode) = &cfg.permission_mode {
        argv.extend(["--permission-mode".into(), mode.clone()]);
    }
    if cfg.yolo {
        argv.push("--dangerously-skip-permissions".into());
    }
    // Register the workspacer MCP facade (supervisors) as an inline config.
    if let Some(mcp_url) = &cfg.facade.mcp_url {
        let config = json!({ "mcpServers": { "workspacer": { "type": "http", "url": mcp_url } } });
        argv.extend(["--mcp-config".into(), config.to_string()]);
    }
    argv.extend(cfg.extra_args.iter().cloned());
    argv
}

/// Splice version-gated flags in right after `build_argv`'s fixed head (it
/// ends with `--replay-user-messages`), ahead of `--resume`, the model flags
/// and the caller's extra args.
fn insert_after_fixed_head(argv: &mut Vec<String>, flags: Vec<String>) {
    let at = argv
        .iter()
        .position(|a| a == "--replay-user-messages")
        .map_or(argv.len(), |i| i + 1);
    argv.splice(at..at, flags);
}

async fn run_session(
    store: &SessionStore,
    conv: &ConversationStore,
    cfg: SpawnConfig,
    seeded_tasks: TaskFold,
) -> anyhow::Result<()> {
    let session_id = cfg.session_id.clone();
    let startup_started = std::time::Instant::now();
    let mut argv = build_argv(&cfg);
    // ONE `--version` probe per spawn (`cli_version`: cached per resolved
    // binary, negative-cached, single-flight) decides every version-gated
    // flag. Gated flags go right after the fixed head, found by name, so
    // they never land after a variadic option in the caller's extra args.
    let version = cli_version(&cfg.bin, &cfg.cwd, &cfg.env).await;
    // Hooks an earlier version merged into this account's settings would fire
    // for this session too, a process per hook; the stream needs none of them.
    let env = cfg.env.clone();
    let _ = tokio::task::spawn_blocking(move || crate::daemon::init::strip_legacy_for(&env)).await;
    let settings_choose = settings_choose_thinking_display(&cfg.cwd, &cfg.env, &cfg.extra_args);
    let mut gated = thinking_display_args(version, &cfg.extra_args, settings_choose);
    // Hook lifecycle frames feed the row's `active_hooks` (see
    // `claude_status`); an older CLI would refuse the unknown flag.
    gated.extend(super::claude_status::hook_events_args(version, &argv));
    insert_after_fixed_head(&mut argv, gated);
    // The CLI leads its own process group (see `ProviderGroup`): its MCP
    // servers and background shells go down with it instead of being
    // orphaned, and it cannot outlive the app.
    let mut command = Command::new(&cfg.bin);
    command.args(&argv).envs(&cfg.env);
    if let Some((key, value)) = todo_tools_env(&cfg.env, std::env::var_os(TODO_TOOLS_ENV)) {
        command.env(key, value);
    }
    if let Some((key, value)) =
        file_checkpointing_env(&cfg.env, std::env::var_os(FILE_CHECKPOINTING_ENV))
    {
        command.env(key, value);
    }
    let mut group = crate::provider_group::ProviderGroup::spawn(
        command
            .current_dir(&cfg.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .scrub_host_authority()
            .no_console_window(),
    )
    .with_context(|| format!("spawning `{} {}`", cfg.bin, argv.join(" ")))?;
    let child = group.child_mut();

    let mut stdin = child.stdin.take().context("claude stream: no stdin")?;
    let stdout = child.stdout.take().context("claude stream: no stdout")?;
    let mut lines = BufReader::new(stdout).lines();

    // Surface the CLI's stderr in the daemon log — it's the only place launch
    // failures (bad flag, auth) explain themselves.
    if let Some(stderr) = child.stderr.take() {
        let sid = session_id.clone();
        tokio::spawn(async move {
            let mut err_lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = err_lines.next_line().await {
                tracing::debug!(session = %sid, line = %line, "claude stream stderr");
            }
        });
    }

    // Serialize all stdin writes through one task that owns the pipe, so the
    // several send sites (prompts, control responses, control requests) never
    // contend for the writer. Dropping `out_tx` (on return) closes stdin,
    // which is also how the CLI is told to wind down.
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    tokio::spawn(async move {
        while let Some(v) = out_rx.recv().await {
            let mut line = v.to_string();
            line.push('\n');
            if stdin.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            let _ = stdin.flush().await;
        }
        let _ = stdin.shutdown().await;
    });

    // Store-facing channels: prompts, approvals, answers, model switches,
    // permission modes, interrupts.
    let (tx, mut rx) = mpsc::unbounded_channel::<ManagedPrompt>();
    store.register_managed_prompt(&session_id, tx);
    let (dtx, mut drx) = mpsc::unbounded_channel::<crate::session::ManagedDecision>();
    store.register_managed_decision(&session_id, dtx);
    let (atx, mut arx) = mpsc::unbounded_channel::<ManagedAnswer>();
    store.register_managed_answer(&session_id, atx);
    let (mtx, mut mrx) = mpsc::unbounded_channel::<crate::session::ModelSwitch>();
    store.register_managed_model_switch(&session_id, mtx);
    // `/model` prefers this one: it answers only once the CLI confirmed.
    let (cmtx, mut cmrx) = mpsc::unbounded_channel::<ConfirmedModelSwitch>();
    store.register_managed_confirmed_model_switch(&session_id, cmtx);
    let (ptx, mut prx) = mpsc::unbounded_channel::<ManagedPermissionSwitch>();
    store.register_managed_permission_mode(&session_id, ptx);
    let (itx, mut irx) = mpsc::unbounded_channel::<()>();
    store.register_managed_interrupt(&session_id, itx);
    // Background-task control: the claude pid anchors every task-process
    // proof, and stops ride the CLI's own `stop_task` request — never a signal.
    let (sttx, mut strx) = mpsc::unbounded_channel::<ManagedTaskStop>();
    store.register_managed_task_control(
        &session_id,
        ManagedTaskControl {
            provider_pid: Some(group.id()),
            stop: sttx,
        },
    );
    // Conversation-history controls: `/compact` and `rewind_files`.
    let (sctx, mut scrx) = mpsc::unbounded_channel::<ManagedSessionControl>();
    store.register_managed_session_control(&session_id, sctx);
    // Auto-approve flag, live-switchable via the yolo half of
    // `/permission-mode`'s managed vocabulary as well as the structural
    // switch. A yolo *spawn* also bypasses at the source, but flipping this on
    // later auto-answers whatever `can_use_tool` still arrives.
    let yolo_live = Arc::new(AtomicBool::new(cfg.yolo));
    store.register_managed_yolo(&session_id, yolo_live.clone(), cfg.yolo);
    // Live status: MCP status/reconnect, fast mode, the receipt interrupt.
    let (status_tx, mut status_rx) =
        mpsc::unbounded_channel::<crate::session::provider_status::StatusControl>();
    store.register_managed_status_control(&session_id, status_tx);
    let mut live_status = super::claude_status::ClaudeStatus::default();
    let mut status_open = true;
    super::claude_status::reset(store, &session_id);

    // The SDK-parity handshake. The CLI tolerates traffic before the response
    // lands, so nothing blocks on it.
    let mut next_ctl: u64 = 0;
    let mut pending_controls: HashMap<String, PendingControl> = HashMap::new();
    send_control(
        &out_tx,
        &mut next_ctl,
        &mut pending_controls,
        json!({ "subtype": "initialize", "hooks": null }),
        PendingControl::Initialize(startup_started),
    );

    let mut cur_mode = SessionMode::Input;
    let mut acc = UsageAcc::new();
    acc.seed_model(cfg.model.as_deref());
    let mut totals = StreamTotals {
        tasks: seeded_tasks,
        ..StreamTotals::default()
    };
    // Control requests awaiting the user — approvals, questions and MCP
    // elicitations — in ONE FIFO whose head is the card (see ParkedCanUse).
    let mut parked: VecDeque<ParkedCanUse> = VecDeque::new();
    // Whether an async Agent/Task SUBAGENT is running in the background. While
    // true, the parent's dispatch-turn `result` is held busy instead of idling
    // the session (the subagent is still working). Ambient background tasks
    // (`local_bash` shells etc.) never set this — they only feed the session's
    // wire-visible `background_tasks` count.
    let mut bg_tasks_active = false;
    // Whether a turn-closing `result`'s Idle was swallowed because a subagent
    // was still running — the drain frame owes it back (see handle_line).
    let mut idle_suppressed = false;
    // A resumed session reuses its row; a previous life's task count must not
    // survive into this one, and nothing that life launched is still running.
    store.set_background_tasks(&session_id, 0);
    store.update_background_task_list(&session_id, |tasks| {
        background_tasks::end_all(tasks, unix_ms())
    });
    // Role instructions to prepend to the first prompt only (supervisors).
    let mut pending_instructions: Option<String> = cfg.facade.instructions.clone();

    loop {
        tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(line)) => {
                    let line = line.trim();
                    if line.is_empty() { continue; }
                    let Ok(value) = serde_json::from_str::<Value>(line) else {
                        tracing::debug!(session = %session_id, line = %line, "claude stream: unparsed stdout line");
                        continue;
                    };
                    if live_status.observe(&value, store, conv, &session_id, &totals.protocol, &out_tx) {
                        continue;
                    }
                    handle_line(
                        &value, store, conv, &session_id, &out_tx,
                        &mut cur_mode, &mut acc, &mut totals,
                        &yolo_live, &mut parked,
                        &mut pending_controls, &mut bg_tasks_active, &mut idle_suppressed,
                    );
                }
                Ok(None) => break, // stdout EOF — child is exiting
                Err(err) => return Err(err.into()),
            },
            msg = rx.recv() => match msg {
                Some(ManagedPrompt { text, delivery, sender, uuid, images }) => {
                    // Echo the user's message, but prepend the role
                    // instructions (once) to what's actually sent to the agent.
                    // A message invoking a known slash command echoes as the
                    // same SlashCommand item the transcript tailer emits for
                    // the CLI's echo row (clients dedup the pair), so the GUI
                    // shows a command card immediately instead of a raw
                    // "/foo" bubble.
                    // The echo carries the uuid the frame is sent with: the
                    // id `rewind_files` and a fork point name this message by.
                    // NOT for a message sent while a turn runs: the CLI folds
                    // a steer into the running turn under a uuid of its own
                    // (observed live on 2.1.299: our stamped uuid never
                    // reached the transcript), so no rewind or fork can name
                    // it, and an echo without a uuid offers neither.
                    // The caller's uuid when it named one (so it can match
                    // this message's receipts), else a fresh one: the frame,
                    // the echo (when it carries one) and the uuid reported
                    // back to the hub are always this same value.
                    let uuid = uuid.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                    let steering = matches!(
                        cur_mode,
                        SessionMode::Responding | SessionMode::Approval | SessionMode::Question
                    );
                    let echo = slash_command_send_item(&text, &acc)
                        .unwrap_or(ConversationItem::UserMessage { text: text.clone(), uuid: (!steering).then(|| uuid.clone()), timestamp: None });
                    conv.push(&session_id, vec![echo]);
                    let sent = match pending_instructions.take() {
                        Some(instr) => format!("{instr}\n\n{text}"),
                        None => text,
                    };
                    // Busy only decides the older-CLI fallback (interrupt, then
                    // send). Every send of ours flips the mode to Responding
                    // (`note_user_send`) until a `result` idles it, and the
                    // aborted turn of our own fallback interrupt does not idle
                    // it (`fallback_interrupt_owed`). Known gap: when a turn
                    // ends while an earlier steer of ours is still queued, the
                    // gap before that queued turn's first frame reads idle, so
                    // a `now` there is sent plain — the CLI may already have
                    // folded the steer into the finished turn, and nothing on
                    // a pre-2.1.286 wire says which.
                    let busy = matches!(
                        cur_mode,
                        SessionMode::Responding | SessionMode::Approval | SessionMode::Question
                    );
                    let (interrupt_first, mut frame) =
                        user_frame(&sent, &uuid, delivery, sender, &totals.protocol, busy);
                    // Attached uploads ride ahead of the text as image blocks.
                    crate::session::images::prepend_claude_blocks(&mut frame, &images);
                    if interrupt_first {
                        totals.protocol.fallback_interrupt_owed = true;
                        // An older CLI can't be told "now": stop the turn, and
                        // the message (written right after, so the CLI reads it
                        // second) starts the next one.
                        send_control(
                            &out_tx,
                            &mut next_ctl,
                            &mut pending_controls,
                            json!({ "subtype": "interrupt" }),
                            PendingControl::Interrupt,
                        );
                    }
                    totals.protocol.remember_sent(uuid);
                    let _ = out_tx.send(frame);
                    note_user_send(store, &session_id, &mut cur_mode);
                }
                None => break, // managed input dropped → terminated
            },
            decision = drx.recv() => match decision {
                Some(decision) => {
                    resolve_approval(store, &session_id, &out_tx, &mut cur_mode, &mut parked, &decision);
                }
                None => break,
            },
            answer = arx.recv() => match answer {
                Some(ans) => {
                    resolve_question(store, conv, &session_id, &out_tx, &mut cur_mode, &mut acc, &mut parked, &ans);
                }
                None => break,
            },
            switch = mrx.recv() => match switch {
                Some(sw) => {
                    // `set_model` is real on this transport (verified: the next
                    // turn runs the new model). Effort rides the general
                    // `apply_flag_settings` control with `effortLevel`, which
                    // the CLI applies from the next turn (verified on CLI
                    // 2.1.299: spawned `--effort high`, switched to `low`, and
                    // the next assistant row recorded `effort: "low"`).
                    send_switch(&out_tx, &mut next_ctl, &mut pending_controls, sw, None);
                }
                None => break,
            },
            confirmed = cmrx.recv() => match confirmed {
                Some(ConfirmedModelSwitch { switch, reply }) => {
                    let requests =
                        usize::from(switch.model.is_some()) + usize::from(switch.effort.is_some());
                    let ack = SwitchAck::new(requests, reply);
                    send_switch(&out_tx, &mut next_ctl, &mut pending_controls, switch, Some(ack));
                }
                None => break,
            },
            psw = prx.recv() => match psw {
                Some(psw) => {
                    let request = json!({ "subtype": "set_permission_mode", "mode": psw.mode });
                    send_control(
                        &out_tx,
                        &mut next_ctl,
                        &mut pending_controls,
                        request,
                        PendingControl::SetPermissionMode(psw),
                    );
                }
                None => break,
            },
            control = status_rx.recv(), if status_open => match control {
                Some(control) => live_status.request(&out_tx, control),
                // Deregistered (terminating): the input channel ends the loop.
                None => status_open = false,
            },
            _ = irx.recv() => {
                send_control(
                    &out_tx,
                    &mut next_ctl,
                    &mut pending_controls,
                    json!({ "subtype": "interrupt" }),
                    PendingControl::Interrupt,
                );
            },
            stop = strx.recv() => {
                if let Some(stop) = stop {
                    let running = store.get(&session_id).is_some_and(|s| {
                        s.background_task_list
                            .iter()
                            .any(|t| t.id == stop.task_id && t.is_running())
                    });
                    if running {
                        let request = json!({ "subtype": "stop_task", "task_id": stop.task_id });
                        send_control(
                            &out_tx,
                            &mut next_ctl,
                            &mut pending_controls,
                            request,
                            PendingControl::StopTask(stop),
                        );
                    } else {
                        let _ = stop.reply.send(Err("no running background task with that id".into()));
                    }
                }
            },
            control = scrx.recv() => {
                if let Some(control) = control {
                    session_control(
                        control, store, conv, &session_id, &out_tx, &mut next_ctl,
                        &mut pending_controls, &mut totals.protocol, &mut cur_mode,
                    );
                }
            },
            // Observed without reaping: the group teardown below still needs
            // the unreaped CLI to pin its process-group id.
            _ = group.exited() => {
                tracing::info!(session = %session_id, "claude stream child exited");
                // The unbiased select! can pick this arm while the CLI's final
                // lines (the `result` carrying the error/usage/Idle) still sit
                // buffered in the reader — drain them before winding down so
                // they aren't silently dropped. The child is gone, so its
                // stdout hits EOF instead of blocking.
                while let Ok(Some(line)) = lines.next_line().await {
                    let line = line.trim();
                    if line.is_empty() { continue; }
                    let Ok(value) = serde_json::from_str::<Value>(line) else { continue; };
                    if live_status.observe(&value, store, conv, &session_id, &totals.protocol, &out_tx) {
                        continue;
                    }
                    handle_line(
                        &value, store, conv, &session_id, &out_tx,
                        &mut cur_mode, &mut acc, &mut totals,
                        &yolo_live, &mut parked,
                        &mut pending_controls, &mut bg_tasks_active, &mut idle_suppressed,
                    );
                }
                break;
            }
        }
    }

    // Closing stdin is the CLI's own wind-down signal: it flushes its
    // transcript (what a later resume reads) and stops its MCP servers. Then
    // the group goes, so nothing it started outlives the session.
    drop(out_tx);
    let teardown = group.shutdown(STREAM_EXIT_GRACE).await;
    tracing::info!(session = %session_id, ?teardown, "claude stream provider torn down");
    Ok(())
}

/// How long a Claude CLI gets to exit on its own after stdin closes before
/// its process group is terminated.
const STREAM_EXIT_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

fn unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The CLI reports its permission mode on `system/init` and on every
/// `system/status` (including a change the CLI made itself — a
/// `setMode` session grant, or the user's own Shift+Tab in an attached TUI).
/// Mirror it onto the session so clients see the mode actually in force.
fn observe_permission_mode(store: &SessionStore, session_id: &str, value: &Value) {
    if value.get("type").and_then(Value::as_str) != Some("system") {
        return;
    }
    if !matches!(
        value.get("subtype").and_then(Value::as_str),
        Some("init" | "status")
    ) {
        return;
    }
    if let Some(mode) = value
        .get("permissionMode")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    {
        store.set_observed_permission_mode(session_id, mode);
    }
}

/// Fold a frame's `task_*` / live-set / launch-result facts into the session's
/// background-task list, then try to PROVE the process behind any running
/// shell that has none yet (see [`background_tasks::discover_process`]).
fn observe_background_tasks(store: &SessionStore, session_id: &str, value: &Value) {
    let events = background_tasks::parse_frame(value);
    if events.is_empty() {
        return;
    }
    let now = unix_ms();
    let provider_pid = store
        .managed_task_control(session_id)
        .and_then(|c| c.provider_pid);
    let claude_session = value
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    store.update_background_task_list(session_id, |tasks| {
        let mut changed = false;
        for event in events {
            changed |= background_tasks::apply(tasks, event, now);
        }
        background_tasks::stamp_session(tasks, claude_session);
        if let Some(pid) = provider_pid {
            changed |= prove_task_processes(pid, tasks);
        }
        changed
    });
}

/// Attach a verified pid to running shell tasks that lack one.
pub(crate) fn prove_task_processes(
    provider_pid: u32,
    tasks: &mut [background_tasks::BackgroundTask],
) -> bool {
    let mut changed = false;
    for task in tasks
        .iter_mut()
        .filter(|t| t.is_running() && t.process.is_none() && t.task_type == "local_bash")
    {
        if let Some(vp) = background_tasks::discover_process(provider_pid, task) {
            task.pid = Some(vp.pid);
            task.process = Some(vp);
            changed = true;
        }
    }
    changed
}

/// Write the control request(s) a live model/effort switch needs, each
/// parked with the caller's `ack` (if it waits for the CLI's verdict).
fn send_switch(
    out_tx: &mpsc::UnboundedSender<Value>,
    next_ctl: &mut u64,
    pending_controls: &mut HashMap<String, PendingControl>,
    switch: crate::session::ModelSwitch,
    ack: Option<SwitchAck>,
) {
    if let Some(model) = switch.model {
        send_control(
            out_tx,
            next_ctl,
            pending_controls,
            json!({ "subtype": "set_model", "model": model }),
            PendingControl::SetModel {
                model,
                ack: ack.clone(),
            },
        );
    }
    if let Some(effort) = switch.effort {
        send_control(
            out_tx,
            next_ctl,
            pending_controls,
            effort_request(&effort),
            PendingControl::SetEffort { effort, ack },
        );
    }
}

/// Carry out one conversation-history control.
///
/// * `Compact` sends `/compact [instructions]` as an ordinary user message:
///   the documented headless path ("Send `/compact` as a prompt string",
///   Agent SDK agent-loop docs), verified live on CLI 2.1.299 — the CLI
///   answers with `status: compacting`, `status: null`, a
///   `compact_boundary {trigger: "manual"}` and a zero-turn `result`. Never
///   prefixed with the role instructions (the CLI would no longer read it as
///   a command). Replies once the message is written; the boundary itself
///   arrives on the conversation.
/// * `RewindFiles` is the CLI's `rewind_files {user_message_id, dry_run}`
///   control request; its result object (`canRewind`, `error`,
///   `filesChanged`, `insertions`, `deletions`, `skippedLinks`) is the reply.
/// * `Revert` is Codex's; Claude rewinds files, not turns.
#[allow(clippy::too_many_arguments)]
fn session_control(
    control: ManagedSessionControl,
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    next_ctl: &mut u64,
    pending_controls: &mut HashMap<String, PendingControl>,
    protocol: &mut CliProtocol,
    cur_mode: &mut SessionMode,
) {
    let ManagedSessionControl { action, reply } = control;
    match action {
        SessionControlAction::Compact { instructions } => {
            let args = instructions
                .map(|i| i.trim().to_string())
                .filter(|i| !i.is_empty());
            let text = match &args {
                Some(args) => format!("/compact {args}"),
                None => "/compact".to_string(),
            };
            conv.push(
                session_id,
                vec![ConversationItem::SlashCommand {
                    name: "compact".into(),
                    args,
                    timestamp: None,
                }],
            );
            let uuid = uuid::Uuid::new_v4().to_string();
            let busy = matches!(
                cur_mode,
                SessionMode::Responding | SessionMode::Approval | SessionMode::Question
            );
            let (_, frame) = user_frame(
                &text,
                &uuid,
                Delivery::Steer,
                MessageSender::Human,
                protocol,
                busy,
            );
            protocol.remember_sent(uuid);
            let sent = out_tx.send(frame).is_ok();
            note_user_send(store, session_id, cur_mode);
            let _ = reply.send(if sent {
                Ok(json!({ "queued": true }))
            } else {
                Err("session driver is gone".into())
            });
        }
        SessionControlAction::RewindFiles {
            user_message_id,
            dry_run,
        } => {
            let mut request =
                json!({ "subtype": "rewind_files", "user_message_id": user_message_id });
            if dry_run {
                request["dry_run"] = json!(true);
            }
            send_control(
                out_tx,
                next_ctl,
                pending_controls,
                request,
                PendingControl::RewindFiles(reply),
            );
        }
        // A Claude fork point is read from the transcript, not the driver.
        SessionControlAction::ForkPoint { .. } => {
            let _ = reply.send(Err(
                "a Claude fork point is resolved from the session transcript".into(),
            ));
        }
        SessionControlAction::Revert { .. } => {
            let _ = reply.send(Err(
                "Claude does not revert conversation turns in place; use claude.rewindFiles to restore files, or agents.fork with atMessageId to continue from an earlier point".into(),
            ));
        }
    }
}

/// The live effort switch: `apply_flag_settings` merges `effortLevel` into the
/// session's flag-settings layer, applied from the next turn. The CLI takes a
/// level name (and `ultracode`), so the value passes through verbatim and a
/// level it refuses comes back as a control error.
fn effort_request(effort: &str) -> Value {
    json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": effort } })
}

/// Queue a control request to the CLI, parking what the eventual
/// `control_response` should resolve. Request ids are `wks-<n>` so they can't
/// collide with the CLI's own (UUIDs).
fn send_control(
    out_tx: &mpsc::UnboundedSender<Value>,
    next_ctl: &mut u64,
    pending_controls: &mut HashMap<String, PendingControl>,
    request: Value,
    pending: PendingControl,
) {
    *next_ctl += 1;
    let request_id = format!("wks-{next_ctl}");
    pending_controls.insert(request_id.clone(), pending);
    let _ = out_tx.send(json!({
        "type": "control_request", "request_id": request_id, "request": request
    }));
}

/// The CLI relays an MCP server's elicitation (`elicitation/create`) as
/// `control_request {subtype:"elicitation", mcp_server_name, message,
/// mode?:"form"|"url", url?, elicitation_id?, requested_schema?,
/// property_order?, title?, display_name?, description?}` and waits for
/// `{action:"accept"|"decline"|"cancel", content?}` (CLI 2.1.299's own
/// control schema; with no answer — or an error reply — it cancels).
///
/// It queues as a question card (see [`super::elicitation`]) behind whatever
/// is already parked — even under yolo, since it asks for the user's data,
/// not permission. A schema the card cannot express, or a url that is not
/// http(s), is declined with a visible notice.
#[allow(clippy::too_many_arguments)]
fn park_elicitation(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    parked: &mut VecDeque<ParkedCanUse>,
    request_id: Value,
    request: &Value,
) {
    let (server, card) = elicitation::claude_card(request);
    let message = request.get("message").and_then(Value::as_str).unwrap_or("");
    let (form, questions) = match card {
        Ok(card) => card,
        Err(FormError::Unsupported(why)) => {
            tracing::warn!(session = %session_id, server = %server, why = %why, "claude stream: MCP elicitation declined — unsupported form");
            let _ = out_tx.send(control_success(&request_id, json!({ "action": "decline" })));
            let asked = Some(message.trim())
                .filter(|m| !m.is_empty())
                .map(|m| format!(" It asked: “{m}”"))
                .unwrap_or_default();
            apply_updates(
                store,
                conv,
                session_id,
                vec![AgentUpdate::Notice(format!(
                    "⚠️ The MCP server `{server}` asked for input Workspacer can't show ({why}), so the request was declined.{asked}"
                ))],
                cur_mode,
                acc,
            );
            return;
        }
    };
    let mut raw = request.clone();
    if let Some(obj) = raw.as_object_mut() {
        obj.insert("pending_id".into(), json!(pending_id(&request_id)));
    }
    park(
        store,
        session_id,
        cur_mode,
        parked,
        ParkedCanUse {
            request_id,
            input: Value::Null,
            card: Pending::Question { questions, raw },
            kind: ParkedKind::Elicitation(form),
        },
    );
}

/// Handle one stdout line: our control responses, the CLI's control requests
/// (approvals / questions), and plain events via [`translate`].
#[allow(clippy::too_many_arguments)]
fn handle_line(
    value: &Value,
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    totals: &mut StreamTotals,
    yolo: &AtomicBool,
    parked: &mut VecDeque<ParkedCanUse>,
    pending_controls: &mut HashMap<String, PendingControl>,
    bg_tasks_active: &mut bool,
    idle_suppressed: &mut bool,
) {
    // Background-task enrichment rides beside, never inside, the state
    // machine below: it reads the same frames and owns only the task list.
    observe_background_tasks(store, session_id, value);
    observe_permission_mode(store, session_id, value);
    // Subagent rows from the same task frames, so children show without
    // depending on hook delivery (see claude_subagents::stream_frame).
    store.observe_claude_stream_subagents(session_id, value);
    match value.get("type").and_then(Value::as_str).unwrap_or("") {
        // The CLI answered one of our control requests.
        "control_response" => {
            let response = value.get("response").unwrap_or(&Value::Null);
            let Some(request_id) = response.get("request_id").and_then(Value::as_str) else {
                return;
            };
            let Some(pending) = pending_controls.remove(request_id) else {
                return;
            };
            let error =
                (response.get("subtype").and_then(Value::as_str) != Some("success")).then(|| {
                    response
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("control request failed")
                        .to_string()
                });
            match (pending, error) {
                (PendingControl::Initialize(started), None) => {
                    tracing::info!(session = %session_id, provider = "claude", stage = "provider_initialized",
                        elapsed_ms = started.elapsed().as_millis() as u64, outcome = "ok", "spawn-timing");
                    // The same catalog `commands_changed` carries (see translate).
                    if let Some(commands) = response
                        .pointer("/response/commands")
                        .filter(|c| c.is_array())
                    {
                        apply_updates(
                            store,
                            conv,
                            session_id,
                            vec![AgentUpdate::CommandCatalog(commands.clone())],
                            cur_mode,
                            acc,
                        );
                    }
                }
                (PendingControl::Initialize(started), Some(err)) => {
                    tracing::info!(session = %session_id, provider = "claude", stage = "provider_initialized",
                        elapsed_ms = started.elapsed().as_millis() as u64, outcome = "error", "spawn-timing");
                    tracing::warn!(session = %session_id, error = %err, "claude stream: initialize failed");
                }
                (PendingControl::StopTask(stop), err) => {
                    if let Some(err) = &err {
                        tracing::warn!(session = %session_id, task = %stop.task_id, error = %err, "claude stream: stop_task refused");
                    }
                    let _ = stop.reply.send(err.map_or(Ok(()), Err));
                }
                (PendingControl::RewindFiles(reply), err) => {
                    let result = match err {
                        Some(err) => Err(err),
                        None => Ok(response
                            .get("response")
                            .cloned()
                            .unwrap_or_else(|| json!({}))),
                    };
                    let _ = reply.send(result);
                }
                (PendingControl::Interrupt, Some(err)) => {
                    tracing::warn!(session = %session_id, error = %err, "claude stream: interrupt failed");
                }
                (PendingControl::Interrupt, None) => {
                    // The receipt (`interrupt_receipt_v1`) names the queued
                    // user messages by uuid. Ours still queued will run after
                    // the interrupt — resending them would deliver twice.
                    let receipt = response.get("response");
                    let still_queued = totals
                        .protocol
                        .ours(receipt.and_then(|r| r.get("still_queued")));
                    let cancelled = totals
                        .protocol
                        .ours(receipt.and_then(|r| r.get("cancelled")));
                    if !still_queued.is_empty() || !cancelled.is_empty() {
                        tracing::info!(session = %session_id, ?still_queued, ?cancelled, "claude stream: interrupt receipt");
                    }
                }
                (PendingControl::SetEffort { effort, ack }, None) => {
                    tracing::info!(session = %session_id, effort = %effort, "claude stream: effort switched (next turn)");
                    if let Some(ack) = ack {
                        ack.settle(None);
                    }
                }
                // A refused switch is reported to its caller (the `/model`
                // answer), never as an `AgentUpdate::Error`: that becomes a
                // "⚠️ Error:" assistant item, which clients read as the
                // worker having died and which runs into a streaming reply.
                (PendingControl::SetEffort { effort, ack }, Some(err)) => {
                    tracing::warn!(session = %session_id, effort = %effort, error = %err, "claude stream: effort switch rejected");
                    if let Some(ack) = ack {
                        ack.settle(Some(format!("effort switch to '{effort}' failed: {err}")));
                    }
                }
                (PendingControl::SetModel { model, ack }, None) => {
                    if let Some(ack) = ack {
                        ack.settle(None);
                    }
                    tracing::info!(session = %session_id, model = %model, "claude stream: model switched");
                    apply_updates(
                        store,
                        conv,
                        session_id,
                        vec![usage_model(&model)],
                        cur_mode,
                        acc,
                    );
                }
                (PendingControl::SetModel { model, ack }, Some(err)) => {
                    // Same reporting rule as a refused effort switch above.
                    tracing::warn!(session = %session_id, model = %model, error = %err, "claude stream: model switch rejected");
                    if let Some(ack) = ack {
                        ack.settle(Some(format!("model switch to '{model}' failed: {err}")));
                    }
                }
                (PendingControl::SetPermissionMode(psw), None) => {
                    // Success may confirm the mode back (verified: `{"mode":
                    // "acceptEdits"}`); fall back to what we asked for.
                    let confirmed = response
                        .get("response")
                        .and_then(|r| r.get("mode"))
                        .and_then(Value::as_str)
                        .unwrap_or(&psw.mode)
                        .to_string();
                    store.set_observed_permission_mode(session_id, &confirmed);
                    let _ = psw.reply.send(Ok(confirmed));
                }
                (PendingControl::SetPermissionMode(psw), Some(err)) => {
                    let _ = psw.reply.send(Err(err));
                }
            }
        }
        // The CLI is asking us something. `can_use_tool` is the one request
        // we answer meaningfully — approvals and AskUserQuestion both arrive
        // here. Anything else gets an explicit error so the CLI never blocks
        // on a response we'll never send.
        "control_request" => {
            let request_id = value.get("request_id").cloned().unwrap_or(Value::Null);
            let request = value.get("request").unwrap_or(&Value::Null);
            let subtype = request.get("subtype").and_then(Value::as_str).unwrap_or("");
            if subtype == "elicitation" {
                park_elicitation(
                    store, conv, session_id, out_tx, cur_mode, acc, parked, request_id, request,
                );
                return;
            }
            if subtype != "can_use_tool" {
                tracing::debug!(session = %session_id, subtype = %subtype, "claude stream: unsupported control request — declining");
                let _ = out_tx.send(control_error(
                    &request_id,
                    &format!("workspacer does not support '{subtype}'"),
                ));
                return;
            }
            let tool = request
                .get("tool_name")
                .and_then(Value::as_str)
                .unwrap_or("");
            let input = request.get("input").cloned().unwrap_or(Value::Null);
            if tool == "AskUserQuestion" {
                // A question for the human — queued as `Question` even under
                // yolo (auto-approving it without answers would be nonsense).
                let pid = pending_id(&request_id);
                let mut raw = input.clone();
                if let Some(obj) = raw.as_object_mut() {
                    obj.insert("pending_id".into(), json!(pid));
                }
                let questions = questions_from(&input);
                park(
                    store,
                    session_id,
                    cur_mode,
                    parked,
                    ParkedCanUse {
                        request_id,
                        input,
                        card: Pending::Question { questions, raw },
                        kind: ParkedKind::Question,
                    },
                );
                return;
            }
            if yolo.load(Ordering::Relaxed) {
                let _ = out_tx.send(control_success(
                    &request_id,
                    json!({ "behavior": "allow", "updatedInput": input }),
                ));
                return;
            }
            // Queued behind whatever is parked; shown when it is the head.
            let pid = pending_id(&request_id);
            park(
                store,
                session_id,
                cur_mode,
                parked,
                ParkedCanUse {
                    request_id,
                    input,
                    card: Pending::Approval {
                        tool: Some(tool.to_string()),
                        summary: approval_summary(request),
                        raw: approval_raw(request, &pid),
                    },
                    kind: ParkedKind::Approval,
                },
            );
        }
        _ => {
            // The async Agent/Task tool runs as a *background task*: the parent's
            // dispatch turn ends (emitting a `result`) while the subagent keeps
            // working, and a fresh turn resumes only once it drains. Track the
            // live task set so that turn-closing `result` doesn't flip the parent
            // idle mid-subagent — the real idle rides the trailing `result` after
            // the task set empties. (Verified against a CLI 2.1.204 capture.)
            // Only agent tasks hold busy; ambient tasks (background shells, …)
            // update the wire count and nothing else — see
            // [`background_tasks_changed`] for why.
            if let Some((agent_tasks, live_tasks)) = background_tasks_changed(value) {
                let was_holding = *bg_tasks_active;
                *bg_tasks_active = agent_tasks;
                store.set_background_tasks(session_id, live_tasks);
                if agent_tasks && *cur_mode == SessionMode::Input {
                    // A subagent is running while the parent looks idle (its own
                    // turn already closed) — reassert working. Guarded to Input so
                    // a parked approval/question is never clobbered.
                    apply_updates(
                        store,
                        conv,
                        session_id,
                        vec![AgentUpdate::Busy],
                        cur_mode,
                        acc,
                    );
                } else if was_holding && !agent_tasks && *idle_suppressed {
                    // The last busy-holding subagent drained and the parent's own
                    // `result` already had its Idle suppressed — pay the idle debt
                    // NOW. The trailing `result` usually does this, but when other
                    // ambient tasks (a background shell) keep the set non-empty
                    // the CLI never closes the set, and waiting latched the
                    // session busy. Guarded to Responding so a parked
                    // approval/question survives.
                    *idle_suppressed = false;
                    if *cur_mode == SessionMode::Responding {
                        apply_updates(
                            store,
                            conv,
                            session_id,
                            vec![AgentUpdate::Idle],
                            cur_mode,
                            acc,
                        );
                    }
                }
                return;
            }

            let is_result = value.get("type").and_then(Value::as_str) == Some("result");
            let abort_or_error = result_is_abort_or_error(value);
            // The turn our fallback interrupt aborted: our `now` message is
            // already queued behind it, so this is not the end of work.
            let owed_interrupt = is_result
                && std::mem::take(&mut totals.protocol.fallback_interrupt_owed)
                && value.get("terminal_reason").and_then(Value::as_str)
                    == Some("aborted_streaming");
            // Hold the turn-closing `result` busy iff a background SUBAGENT is
            // still running and this isn't an interrupt/error.
            let suppress_idle = is_result && *bg_tasks_active && !abort_or_error;
            if abort_or_error {
                *bg_tasks_active = false;
            }

            // A real turn-closing `result` drops any dead parked `can_use_tool`
            // requests so a later `/approve` or `/answer` can't answer a canceled
            // one. A mid-subagent dispatch `result` is NOT the end — keep the
            // parked cards.
            //
            // AskUserQuestion and approvals are dropped silently, as before the
            // queues merged: the CLI has already abandoned them. A parked MCP
            // elicitation is answered `cancel` — the CLI's own "nobody
            // answered" (what it returns itself on abort or closed input) — so
            // the MCP server is never left waiting on a dialog that is gone.
            if is_result && !suppress_idle {
                for dead in parked.drain(..) {
                    if matches!(dead.kind, ParkedKind::Elicitation(_)) {
                        let _ = out_tx.send(control_success(
                            &dead.request_id,
                            json!({ "action": "cancel" }),
                        ));
                    }
                }
            }
            let mut updates = translate(value, totals);
            if owed_interrupt {
                updates.retain(|u| !matches!(u, AgentUpdate::Idle));
            } else if suppress_idle {
                let before = updates.len();
                updates.retain(|u| !matches!(u, AgentUpdate::Idle));
                // Remember the swallowed Idle: the drain branch above owes it
                // back if the subagent finishes without a trailing `result`.
                if updates.len() < before {
                    *idle_suppressed = true;
                }
            } else if updates
                .iter()
                .any(|u| matches!(u, AgentUpdate::Busy | AgentUpdate::Idle))
            {
                // Fresh activity (a new turn's Busy) or a delivered Idle settles
                // the debt — a later subagent drain must not flip a LIVE turn
                // back to Input.
                *idle_suppressed = false;
            }
            // The init frame's inventory is names-only (translate is pure);
            // stamp file sizes on it here, where disk access is fine.
            for update in &mut updates {
                if let AgentUpdate::Capabilities(caps) = update {
                    enrich_inventory(caps, value.get("cwd").and_then(Value::as_str));
                }
            }
            if !updates.is_empty() {
                apply_updates(store, conv, session_id, updates, cur_mode, acc);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn deny_message_carries_the_users_note() {
        assert_eq!(super::deny_message(None), "The user denied this tool use.");
        assert_eq!(
            super::deny_message(Some("run the linter first".into())),
            "The user denied this tool use and said: run the linter first"
        );
    }

    use super::*;
    use crate::session::state::PlanStatus;

    fn t(value: Value) -> Vec<AgentUpdate> {
        translate(&value, &mut StreamTotals::default())
    }

    #[test]
    fn system_status_requesting_is_busy() {
        assert_eq!(
            t(json!({ "type": "system", "subtype": "status", "status": "requesting" })),
            vec![AgentUpdate::Busy]
        );
        assert!(t(json!({ "type": "system", "subtype": "status", "status": "idle" })).is_empty());
    }

    #[test]
    fn system_init_names_the_model() {
        // init also emits a Capabilities update; the model naming must still be present.
        let updates =
            t(json!({ "type": "system", "subtype": "init", "model": "claude-haiku-4-5" }));
        assert!(updates.contains(&usage_model("claude-haiku-4-5")));
    }

    #[test]
    fn message_start_is_busy_with_model() {
        let updates = t(json!({ "type": "stream_event", "event": {
            "type": "message_start", "message": { "model": "claude-sonnet-4-5" }
        }}));
        assert_eq!(
            updates,
            vec![AgentUpdate::Busy, usage_model("claude-sonnet-4-5")]
        );
    }

    #[test]
    fn text_delta_is_assistant_text_thinking_is_reasoning() {
        assert_eq!(
            t(json!({ "type": "stream_event", "event": {
                "type": "content_block_delta", "delta": { "type": "text_delta", "text": "hi" }
            }})),
            vec![AgentUpdate::AssistantText("hi".into())]
        );
        // Thinking streams into its own item, keyed by message and block.
        let mut totals = StreamTotals::default();
        translate(
            &json!({ "type": "stream_event", "event": {
                "type": "message_start", "message": { "id": "msg_1", "model": "m" }
            }}),
            &mut totals,
        );
        assert_eq!(
            translate(
                &json!({ "type": "stream_event", "event": {
                    "type": "content_block_delta", "index": 0,
                    "delta": { "type": "thinking_delta", "thinking": "hmm" }
                }}),
                &mut totals,
            ),
            vec![AgentUpdate::Reasoning {
                item_id: "msg_1:0".into(),
                text: "hmm".into(),
                complete: false,
            }]
        );
        // The wrapper's `api_message_id` wins when present.
        assert_eq!(
            translate(
                &json!({ "type": "stream_event", "api_message_id": "msg_2", "event": {
                    "type": "content_block_delta", "index": 2,
                    "delta": { "type": "thinking_delta", "thinking": "more" }
                }}),
                &mut totals,
            ),
            vec![AgentUpdate::Reasoning {
                item_id: "msg_2:2".into(),
                text: "more".into(),
                complete: false,
            }]
        );
    }

    /// Current models omit thinking text by default (`thinking_display:
    /// "updates"`): the deltas carry only an estimate, observed live on CLI
    /// 2.1.299. Nothing to show, so nothing is emitted.
    #[test]
    fn omitted_thinking_emits_nothing() {
        assert!(t(
            json!({ "type": "stream_event", "thinking_display": "updates", "event": {
                "type": "content_block_delta", "index": 0,
                "delta": { "type": "thinking_delta", "thinking": "", "estimated_tokens": 50 }
            }})
        )
        .is_empty());
        // The whole block in the assistant frame is signature-only too.
        assert!(t(
            json!({ "type": "assistant", "message": { "id": "msg_1", "content": [
                { "type": "thinking", "thinking": "", "signature": "CAQS" }
            ]}})
        )
        .is_empty());
        assert!(t(
            json!({ "type": "assistant", "message": { "id": "msg_1", "content": [
                { "type": "redacted_thinking", "data": "opaque" }
            ]}})
        )
        .is_empty());
    }

    /// A thinking block that did not stream (no partial messages for it)
    /// lands whole from the assistant frame; one that streamed is not
    /// repeated.
    #[test]
    fn assistant_thinking_block_lands_once() {
        let frame = json!({ "type": "assistant", "message": { "id": "msg_9", "content": [
            { "type": "thinking", "thinking": "plan it", "signature": "s" }
        ]}});
        assert_eq!(
            t(frame.clone()),
            vec![AgentUpdate::Reasoning {
                item_id: "msg_9".into(),
                text: "plan it".into(),
                complete: false,
            }]
        );
        let mut totals = StreamTotals::default();
        translate(
            &json!({ "type": "stream_event", "api_message_id": "msg_9", "event": {
                "type": "content_block_delta", "index": 0,
                "delta": { "type": "thinking_delta", "thinking": "plan it" }
            }}),
            &mut totals,
        );
        assert!(translate(&frame, &mut totals).is_empty());
    }

    #[test]
    fn compaction_frames_bracket_and_mark_the_boundary() {
        // Shapes observed live on CLI 2.1.299 for `/compact`.
        assert_eq!(
            t(json!({ "type": "system", "subtype": "status", "status": "compacting" })),
            vec![AgentUpdate::Compacting(true)]
        );
        assert_eq!(
            t(
                json!({ "type": "system", "subtype": "status", "status": null, "compact_result": "success" })
            ),
            vec![AgentUpdate::Compacting(false)]
        );
        assert_eq!(
            t(
                json!({ "type": "system", "subtype": "compact_boundary", "compact_metadata": {
                    "trigger": "manual", "pre_tokens": 25000, "post_tokens": 2764,
                    "cumulative_dropped_tokens": 22236, "duration_ms": 2887
                }})
            ),
            vec![AgentUpdate::Compacted {
                trigger: Some("manual".into()),
                pre_tokens: Some(25000),
                post_tokens: Some(2764),
                legacy: false,
            }]
        );
        // A status frame without the key says nothing about compaction.
        assert!(t(json!({ "type": "system", "subtype": "status" })).is_empty());
    }

    /// Summarized thinking is requested only from a CLI known to take the
    /// flag, and never over a choice the user already made.
    #[test]
    fn thinking_display_is_summarized_unless_unknown_or_chosen() {
        let summarized = vec!["--thinking-display".to_string(), "summarized".to_string()];
        assert_eq!(
            thinking_display_args(Some((2, 1, 299)), &[], false),
            summarized
        );
        assert_eq!(
            thinking_display_args(Some((2, 1, 221)), &[], false),
            summarized
        );
        assert!(thinking_display_args(Some((2, 1, 220)), &[], false).is_empty());
        assert!(
            thinking_display_args(None, &[], false).is_empty(),
            "unknown CLI"
        );
        assert!(
            thinking_display_args(Some((2, 1, 299)), &[], true).is_empty(),
            "settings chose"
        );
        for chosen in [
            vec!["--thinking-display".to_string(), "omitted".to_string()],
            vec!["--thinking-display=omitted".to_string()],
            vec!["--thinking".to_string(), "disabled".to_string()],
            vec!["--thinking=disabled".to_string()],
        ] {
            assert!(
                thinking_display_args(Some((2, 1, 299)), &chosen, false).is_empty(),
                "{chosen:?}"
            );
        }
    }

    #[test]
    fn a_settings_file_naming_show_thinking_summaries_is_a_choice() {
        let dir = std::env::temp_dir().join(format!("claudemon-thinking-{}", uuid::Uuid::new_v4()));
        let project = dir.join("project");
        let root = dir.join("config");
        std::fs::create_dir_all(project.join(".claude")).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let env = HashMap::from([(
            "CLAUDE_CONFIG_DIR".to_string(),
            root.to_string_lossy().into_owned(),
        )]);
        let cwd = project.to_string_lossy().into_owned();
        assert!(!settings_choose_thinking_display(&cwd, &env, &[]));
        std::fs::write(root.join("settings.json"), r#"{"model":"opus"}"#).unwrap();
        assert!(!settings_choose_thinking_display(&cwd, &env, &[]));
        std::fs::write(
            project.join(".claude/settings.local.json"),
            r#"{"showThinkingSummaries":false}"#,
        )
        .unwrap();
        assert!(settings_choose_thinking_display(&cwd, &env, &[]));
        std::fs::remove_file(project.join(".claude/settings.local.json")).unwrap();
        std::fs::write(
            root.join("settings.json"),
            r#"{"showThinkingSummaries":true}"#,
        )
        .unwrap();
        assert!(settings_choose_thinking_display(&cwd, &env, &[]));
        std::fs::write(root.join("settings.json"), r#"{"model":"opus"}"#).unwrap();
        // A profile's `--settings`: inline JSON or a file.
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(settings_choose_thinking_display(
            &cwd,
            &env,
            &args(&["--settings", r#"{"showThinkingSummaries":false}"#])
        ));
        assert!(!settings_choose_thinking_display(
            &cwd,
            &env,
            &args(&["--settings", r#"{"model":"opus"}"#])
        ));
        let profile = dir.join("profile.json");
        std::fs::write(&profile, r#"{"showThinkingSummaries":true}"#).unwrap();
        assert!(settings_choose_thinking_display(
            &cwd,
            &env,
            &args(&[&format!("--settings={}", profile.display())])
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The version probe runs in the session's cwd with its env (never the
    /// daemon's directory), re-probes a binary that changed on disk, and
    /// retries a failure instead of caching it.
    #[cfg(unix)]
    #[tokio::test]
    async fn version_probe_runs_in_the_session_and_rekeys_on_change() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("claudemon-probe-{}", uuid::Uuid::new_v4()));
        let work = dir.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let bin = dir.join("claude");
        let write = |body: &str| {
            std::fs::write(&bin, body).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        write(
            "#!/bin/sh\necho \"$PROBE_TAG\" > \"$PWD/probe-ran\"\necho '2.1.250 (Claude Code)'\n",
        );
        let env = HashMap::from([("PROBE_TAG".to_string(), "session-env".to_string())]);
        let cwd = work.to_string_lossy().into_owned();
        let bin_s = bin.to_string_lossy().into_owned();
        let before = probe_key(&bin_s, &env);
        assert_eq!(cli_version(&bin_s, &cwd, &env).await, Some((2, 1, 250)));
        assert_eq!(
            std::fs::read_to_string(work.join("probe-ran"))
                .unwrap()
                .trim(),
            "session-env"
        );
        let daemon_cwd = std::env::current_dir().unwrap();
        assert!(!daemon_cwd.join("probe-ran").exists());
        // An update in place is a new key, probed afresh.
        write("#!/bin/sh\necho '2.1.299 (Claude Code) updated'\n");
        assert_ne!(probe_key(&bin_s, &env), before);
        assert_eq!(cli_version(&bin_s, &cwd, &env).await, Some((2, 1, 299)));
        // A failure is remembered only briefly, as a failure.
        let broken = dir.join("broken").to_string_lossy().into_owned();
        assert_eq!(cli_version(&broken, &cwd, &env).await, None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn checkpointing_is_on_unless_someone_chose() {
        let none = HashMap::new();
        assert_eq!(
            file_checkpointing_env(&none, None),
            Some(("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING", "true"))
        );
        let chosen = HashMap::from([(FILE_CHECKPOINTING_ENV.to_string(), "0".to_string())]);
        assert_eq!(file_checkpointing_env(&chosen, None), None);
        assert_eq!(file_checkpointing_env(&none, Some("false".into())), None);
    }

    #[test]
    fn assistant_tool_use_maps_and_text_is_skipped() {
        // Text already streamed via deltas — re-emitting the whole block here
        // would double it.
        let updates = t(json!({ "type": "assistant", "message": { "content": [
            { "type": "text", "text": "already streamed" },
            { "type": "tool_use", "id": "tu1", "name": "Bash", "input": { "command": "ls" } }
        ]}}));
        assert_eq!(
            updates,
            vec![AgentUpdate::ToolUse {
                id: "tu1".into(),
                name: "Bash".into(),
                input: json!({ "command": "ls" }),
            }]
        );
    }

    #[test]
    fn assistant_todo_write_is_a_plan_not_a_tool_use() {
        let updates = t(json!({ "type": "assistant", "message": { "content": [
            { "type": "tool_use", "id": "tu1", "name": "TodoWrite", "input": { "todos": [
                { "content": "explore", "status": "completed" },
                { "content": "build", "status": "in_progress", "activeForm": "Building" }
            ]}}
        ]}}));
        assert_eq!(updates.len(), 1);
        match &updates[0] {
            AgentUpdate::Plan(plan) => {
                assert_eq!(plan.steps.len(), 2);
                assert_eq!(plan.steps[0].status, PlanStatus::Completed);
                assert_eq!(plan.steps[1].status, PlanStatus::InProgress);
                assert_eq!(plan.steps[1].active_form.as_deref(), Some("Building"));
            }
            other => panic!("expected Plan, got {other:?}"),
        }
    }

    fn plans(updates: &[AgentUpdate]) -> Vec<&crate::session::state::Plan> {
        updates
            .iter()
            .filter_map(|u| match u {
                AgentUpdate::Plan(plan) => Some(plan),
                _ => None,
            })
            .collect()
    }

    fn task_create(tool_id: &str, subject: &str) -> Value {
        json!({ "type": "assistant", "parent_tool_use_id": null, "message": { "content": [
            { "type": "tool_use", "id": tool_id, "name": "TaskCreate",
              "input": { "subject": subject, "description": "d", "activeForm": format!("Doing {subject}") } }
        ]}})
    }

    fn task_created(tool_id: &str, task_id: Value) -> Value {
        json!({ "type": "user", "parent_tool_use_id": null,
            "message": { "content": [
                { "type": "tool_result", "tool_use_id": tool_id, "content": "Task created" }
            ]},
            "tool_use_result": { "task": { "id": task_id, "subject": "x" } } })
    }

    fn task_update(task_id: &str, status: &str) -> Value {
        json!({ "type": "assistant", "message": { "content": [
            { "type": "tool_use", "id": format!("u-{task_id}-{status}"), "name": "TaskUpdate",
              "input": { "taskId": task_id, "status": status } }
        ]}})
    }

    #[test]
    fn task_tools_fold_into_the_session_plan() {
        let mut totals = StreamTotals::default();
        // The create alone has no id yet: a tool card, no plan.
        let updates = translate(&task_create("tc1", "Build"), &mut totals);
        assert!(plans(&updates).is_empty());
        assert!(updates
            .iter()
            .any(|u| matches!(u, AgentUpdate::ToolUse { name, .. } if name == "TaskCreate")));
        // The result's structured `task.id` confirms it (ids read as text or number).
        let updates = translate(&task_created("tc1", json!("1")), &mut totals);
        let plan = plans(&updates);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].steps[0].content, "Build");
        assert_eq!(plan[0].steps[0].status, PlanStatus::Pending);
        assert_eq!(plan[0].steps[0].active_form.as_deref(), Some("Doing Build"));
        translate(&task_create("tc2", "Test"), &mut totals);
        translate(&task_created("tc2", json!(2)), &mut totals);

        let updates = translate(&task_update("1", "in_progress"), &mut totals);
        let plan = plans(&updates);
        assert_eq!(plan[0].steps.len(), 2);
        assert_eq!(plan[0].steps[0].status, PlanStatus::InProgress);
        let updates = translate(&task_update("1", "completed"), &mut totals);
        assert_eq!(plans(&updates)[0].steps[0].status, PlanStatus::Completed);
        // `deleted` removes the task, keeping order of the rest.
        let updates = translate(&task_update("1", "deleted"), &mut totals);
        let plan = plans(&updates);
        assert_eq!(plan[0].steps.len(), 1);
        assert_eq!(plan[0].steps[0].content, "Test");
        // Deleting the last one publishes the now-empty plan.
        let updates = translate(&task_update("2", "deleted"), &mut totals);
        assert!(plans(&updates)[0].steps.is_empty());
    }

    #[test]
    fn subagent_task_tools_never_touch_the_parents_plan() {
        let mut totals = StreamTotals::default();
        translate(&task_create("tc1", "Parent work"), &mut totals);
        translate(&task_created("tc1", json!("1")), &mut totals);
        // A subagent with its own task list, reusing the same task id.
        for mut frame in [
            task_create("sub1", "Child work"),
            task_created("sub1", json!("1")),
            task_update("1", "deleted"),
        ] {
            frame["parent_tool_use_id"] = json!("toolu_agent");
            assert!(translate(&frame, &mut totals).is_empty());
        }
        let updates = translate(&task_update("1", "in_progress"), &mut totals);
        let plan = plans(&updates);
        assert_eq!(plan[0].steps.len(), 1);
        assert_eq!(plan[0].steps[0].content, "Parent work");
        assert_eq!(plan[0].steps[0].status, PlanStatus::InProgress);
    }

    #[test]
    fn todo_write_still_plans_beside_task_tools() {
        let mut totals = StreamTotals::default();
        translate(&task_create("tc1", "Task tool"), &mut totals);
        translate(&task_created("tc1", json!("1")), &mut totals);
        let updates = translate(
            &json!({ "type": "assistant", "message": { "content": [
                { "type": "tool_use", "id": "tw", "name": "TodoWrite", "input": { "todos": [
                    { "content": "legacy", "status": "pending" }
                ]}}
            ]}}),
            &mut totals,
        );
        let plan = plans(&updates);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].steps[0].content, "legacy");
    }

    #[test]
    fn todo_tools_env_opts_in_without_clobbering_a_users_choice() {
        let none = HashMap::new();
        assert_eq!(
            todo_tools_env(&none, None),
            Some(("CLAUDE_CODE_ENABLE_TODO_TOOLS", "1"))
        );
        let mut profile = HashMap::new();
        profile.insert("CLAUDE_CODE_ENABLE_TODO_TOOLS".to_string(), "0".to_string());
        assert_eq!(todo_tools_env(&profile, None), None);
        assert_eq!(todo_tools_env(&none, Some("0".into())), None);
    }

    fn init(version: &str, caps: Value) -> CliProtocol {
        let mut totals = StreamTotals::default();
        translate(
            &json!({ "type": "system", "subtype": "init", "claude_code_version": version, "capabilities": caps }),
            &mut totals,
        );
        totals.protocol
    }

    #[test]
    fn cli_version_parses_and_tolerates_suffixes() {
        assert_eq!(parse_cli_version("2.1.296"), Some((2, 1, 296)));
        assert_eq!(parse_cli_version("2.1.300-beta.1"), Some((2, 1, 300)));
        assert_eq!(parse_cli_version("2.1"), None);
        assert_eq!(parse_cli_version("next"), None);
    }

    #[test]
    fn user_frames_carry_a_uuid_and_priority_only_where_the_cli_supports_it() {
        let human = MessageSender::Human;
        let modern = init("2.1.296", json!(["interrupt_receipt_v1"]));
        let (interrupt, steer) = user_frame("hi", "u-1", Delivery::Steer, human, &modern, true);
        assert!(!interrupt);
        assert_eq!(
            steer,
            json!({ "type": "user", "uuid": "u-1", "priority": "next",
                "message": { "role": "user", "content": [ { "type": "text", "text": "hi" } ] } })
        );
        let (interrupt, now) = user_frame("stop", "u-2", Delivery::Now, human, &modern, true);
        assert!(!interrupt, "a send-now CLI needs no separate interrupt");
        assert_eq!(now["priority"], "now");
        assert_eq!(now["origin"], json!({ "kind": "human" }));
        assert_eq!(now["uuid"], "u-2");
        // An agent's `now` keeps the priority but never claims the user.
        let (_, agent) = user_frame(
            "stop",
            "u-7",
            Delivery::Now,
            MessageSender::Agent,
            &modern,
            true,
        );
        assert_eq!(agent["priority"], "now");
        assert!(agent.get("origin").is_none());

        // Older than 2.1.286: no priority/origin.
        let older = init("2.1.250", json!(["interrupt_receipt_v1"]));
        let (interrupt, steer) = user_frame("hi", "u-3", Delivery::Steer, human, &older, true);
        assert!(!interrupt);
        assert!(steer.get("priority").is_none() && steer.get("origin").is_none());
        assert_eq!(steer["uuid"], "u-3");
        let (interrupt, now) = user_frame("stop", "u-4", Delivery::Now, human, &older, true);
        assert!(interrupt, "busy + unsupported `now` interrupts first");
        assert!(now.get("priority").is_none() && now.get("origin").is_none());
        let (interrupt, _) = user_frame("go", "u-5", Delivery::Now, human, &older, false);
        assert!(!interrupt, "an idle session has no turn to interrupt");

        // Before any init the CLI is unknown and its first turn may not have
        // started: a `now` goes plain — never an interrupt that would abort
        // the first turn and leave both messages unanswered.
        let unknown = CliProtocol::default();
        let (interrupt, frame) = user_frame("hi", "u-6", Delivery::Now, human, &unknown, true);
        assert!(!interrupt);
        assert!(frame.get("priority").is_none() && frame.get("origin").is_none());

        // The version is the primary gate; the capability only vouches when
        // there is no parseable version.
        assert!(init("dev", json!(["interrupt_send_now_v1"])).priority_supported());
        assert!(!init("2.1.250", json!(["interrupt_send_now_v1"])).priority_supported());
        assert!(!init("dev", json!([])).priority_supported());
    }

    #[test]
    fn interrupt_receipts_match_only_our_own_uuids() {
        let mut protocol = CliProtocol::default();
        protocol.remember_sent("ours".into());
        assert_eq!(
            protocol.ours(Some(&json!(["scheduled-trigger", "ours"]))),
            vec!["ours".to_string()]
        );
        assert!(protocol.ours(None).is_empty());
        for n in 0..SENT_UUIDS_KEPT {
            protocol.remember_sent(format!("u{n}"));
        }
        assert!(
            protocol.ours(Some(&json!(["ours"]))).is_empty(),
            "the remembered set is bounded"
        );
    }

    #[test]
    fn live_effort_is_an_apply_flag_settings_request() {
        assert_eq!(
            effort_request("low"),
            json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": "low" } })
        );
    }

    #[test]
    fn assistant_usage_is_context_occupancy() {
        let updates = t(json!({ "type": "assistant", "message": {
            "id": "msg_1",
            "model": "claude-haiku-4-5",
            "content": [],
            "usage": { "input_tokens": 10, "cache_read_input_tokens": 22474,
                       "cache_creation_input_tokens": 4427, "output_tokens": 41,
                       "cache_creation": { "ephemeral_5m_input_tokens": 0,
                                           "ephemeral_1h_input_tokens": 4427 } }
        }}));
        assert_eq!(
            updates,
            vec![
                AgentUpdate::ApiRequest {
                    at_ms: None,
                    message_id: Some("msg_1".into()),
                    // The write landed in the 1-hour bucket.
                    ttl_seconds: Some(3600),
                    context_tokens: 10 + 22474 + 4427,
                    model: Some("claude-haiku-4-5".into()),
                },
                AgentUpdate::Usage {
                    model: Some("claude-haiku-4-5".into()),
                    input_tokens: None,
                    output_tokens: None,
                    cached_input_tokens: None,
                    cost_usd: None,
                    // Input side only — output joins the window next turn.
                    context_tokens: Some(10 + 22474 + 4427),
                    context_window: None,
                }
            ]
        );
    }

    #[test]
    fn user_tool_result_maps_plain_user_text_is_skipped() {
        let updates = t(json!({ "type": "user", "message": { "content": [
            { "type": "tool_result", "tool_use_id": "tu1", "content": "probe-ok" }
        ]}}));
        assert_eq!(
            updates,
            vec![AgentUpdate::ToolResult {
                tool_use_id: "tu1".into(),
                content: "probe-ok".into(),
                is_error: false,
            }]
        );
        assert!(t(json!({ "type": "user", "message": { "content": [
            { "type": "text", "text": "echo of our own send" }
        ]}}))
        .is_empty());
    }

    #[test]
    fn sidechain_events_are_skipped() {
        assert!(t(json!({ "type": "assistant", "parent_tool_use_id": "tu-parent",
            "message": { "content": [ { "type": "tool_use", "id": "x", "name": "Bash", "input": {} } ] }
        }))
        .is_empty());
    }

    #[test]
    fn background_tasks_changed_reports_live_task_set() {
        // A live SUBAGENT (local_agent) holds the parent busy; the CLI sends
        // the full live set on each change.
        assert_eq!(
            background_tasks_changed(&json!({ "type": "system",
                "subtype": "background_tasks_changed",
                "tasks": [{ "task_id": "a", "task_type": "local_agent" }] })),
            Some((true, 1))
        );
        assert_eq!(
            background_tasks_changed(&json!({ "type": "system",
                "subtype": "background_tasks_changed", "tasks": [] })),
            Some((false, 0))
        );
        // A background SHELL (run_in_background Bash — a dev server, a poll
        // loop) is ambient: it counts, but it must NOT hold the session busy.
        // Treating it as busy latched idle sessions "responding" forever when
        // a shell outlived its turn.
        assert_eq!(
            background_tasks_changed(&json!({ "type": "system",
                "subtype": "background_tasks_changed",
                "tasks": [{ "task_id": "b", "task_type": "local_bash" }] })),
            Some((false, 1))
        );
        // Mixed set: busy while the agent lives, and the count is the whole set.
        assert_eq!(
            background_tasks_changed(&json!({ "type": "system",
                "subtype": "background_tasks_changed",
                "tasks": [{ "task_id": "a", "task_type": "local_agent" },
                          { "task_id": "b", "task_type": "local_bash" }] })),
            Some((true, 2))
        );
        // Unknown/future task types default to ambient — the failure mode of
        // wrongly holding busy is a permanent lie, wrongly idling self-heals.
        assert_eq!(
            background_tasks_changed(&json!({ "type": "system",
                "subtype": "background_tasks_changed",
                "tasks": [{ "task_id": "c", "task_type": "local_workflow" }] })),
            Some((false, 1))
        );
        assert_eq!(
            background_tasks_changed(&json!({ "type": "system",
                "subtype": "background_tasks_changed",
                "tasks": [{ "task_id": "z", "task_type": "some_future_type" }] })),
            Some((false, 1))
        );
        // A task with no task_type at all is ambient, not busy.
        assert_eq!(
            background_tasks_changed(&json!({ "type": "system",
                "subtype": "background_tasks_changed",
                "tasks": [{ "task_id": "n" }] })),
            Some((false, 1))
        );
        // Any other frame is None — it isn't a background-task signal.
        assert_eq!(
            background_tasks_changed(&json!({ "type": "system", "subtype": "init" })),
            None
        );
        assert_eq!(
            background_tasks_changed(&json!({ "type": "result", "subtype": "success" })),
            None
        );
        // background_tasks_changed carries nothing for `translate` — it's handled
        // by the driver, not the pure event mapper.
        assert!(t(
            json!({ "type": "system", "subtype": "background_tasks_changed",
            "tasks": [{ "task_id": "a" }] })
        )
        .is_empty());
    }

    /// The false-IDLE direction of the subagent flap: every AGENT kind holds
    /// the parent busy, not just the `local_agent` spelling. A parent waiting
    /// on an in-process teammate or a cloud agent (`/code-review ultra`) is
    /// working, and reading it as done is what made a session say "finished"
    /// while its subagent was still going.
    #[test]
    fn every_agent_task_kind_holds_busy_not_just_local_agent() {
        // Named literally, not read back out of AGENT_TASK_TYPES: the point of
        // this test is WHICH types are in the set, so it must fail if one is
        // dropped from it.
        for kind in ["local_agent", "in_process_teammate", "remote_agent"] {
            assert!(
                AGENT_TASK_TYPES.contains(&kind),
                "{kind} must be classified as agent work"
            );
            assert_eq!(
                background_tasks_changed(&json!({ "type": "system",
                    "subtype": "background_tasks_changed",
                    "tasks": [{ "task_id": "a", "task_type": kind }] })),
                Some((true, 1)),
                "{kind} is another agent doing this session's work — it must hold busy"
            );
            // …and it still holds busy when an ambient shell shares the set.
            assert_eq!(
                background_tasks_changed(&json!({ "type": "system",
                    "subtype": "background_tasks_changed",
                    "tasks": [{ "task_id": "sh", "task_type": "local_bash" },
                              { "task_id": "a", "task_type": kind }] })),
                Some((true, 2)),
                "{kind} beside a shell must still hold busy"
            );
        }
    }

    #[test]
    fn result_abort_and_error_are_flagged_success_is_not() {
        // Success closes the turn normally (held busy only while a task runs).
        assert!(!result_is_abort_or_error(
            &json!({ "type": "result", "subtype": "success", "is_error": false })
        ));
        // A user Esc reports aborted_streaming — always idles.
        assert!(result_is_abort_or_error(&json!({ "type": "result",
            "subtype": "error_during_execution", "terminal_reason": "aborted_streaming" })));
        // A genuine failure — always idles, abandoning any running task.
        assert!(result_is_abort_or_error(
            &json!({ "type": "result", "subtype": "error_during_execution", "is_error": true })
        ));
        // Non-result frames are never abort/error.
        assert!(!result_is_abort_or_error(&json!({ "type": "assistant" })));
    }

    /// THE SUB-AGENT INFLATION BUG, with the shape that produced it.
    ///
    /// `modelUsage` holds one entry per model that ran during the turn. A 200k
    /// parent that delegated to a sub-agent on a 1M model used to adopt 1M as
    /// its OWN window (`.max()` across the entries) and read 5× emptier than it
    /// was — on the one path where we have real provider truth. It is also the
    /// limit half of a token-side absurdity: a client with no direct token count
    /// derives one as `pct × window`, so an inflated window inflates the
    /// reported TOKENS by the same factor.
    #[test]
    fn a_subagents_bigger_window_does_not_inflate_the_parents() {
        let mut totals = StreamTotals::default();
        // The session names its model, exactly as `system/init` does.
        translate(
            &json!({ "type": "system", "subtype": "init", "model": "claude-sonnet-4-5" }),
            &mut totals,
        );
        let updates = translate(
            &json!({ "type": "result", "subtype": "success", "is_error": false,
                "usage": { "input_tokens": 10, "output_tokens": 20 },
                "modelUsage": {
                    "claude-sonnet-4-5": { "contextWindow": 200000 },
                    // The Task tool's sub-agent, on a 1M model.
                    "claude-opus-5[1m]": { "contextWindow": 1000000 }
                } }),
            &mut totals,
        );
        let window = updates.iter().find_map(|u| match u {
            AgentUpdate::Usage { context_window, .. } => Some(*context_window),
            _ => None,
        });
        assert_eq!(
            window,
            Some(Some(200_000)),
            "the parent's OWN entry wins; the sub-agent's window is not the session's"
        );
    }

    /// The two fallbacks, and where the honest unknown starts.
    #[test]
    fn model_usage_window_falls_back_only_where_it_is_unambiguous() {
        let mu = |v: serde_json::Value| v;
        // One entry, no model known yet (turn 1 before any `init` was seen):
        // unambiguous, so use it.
        assert_eq!(
            context_window_from_model_usage(
                Some(&mu(
                    json!({ "claude-sonnet-4-5": { "contextWindow": 200000 } })
                )),
                None
            ),
            Some(200_000)
        );
        // Several entries and no idea which is ours: UNKNOWN, not a favourite.
        // `.max()` used to answer 1M here, which is a guess in the generous
        // direction on the one path that carries real provider truth.
        assert_eq!(
            context_window_from_model_usage(
                Some(&mu(json!({
                    "claude-sonnet-4-5": { "contextWindow": 200000 },
                    "claude-opus-5[1m]": { "contextWindow": 1000000 }
                }))),
                None
            ),
            None
        );
        // A model we know, absent from the map: still unknown rather than
        // borrowing a stranger's number.
        assert_eq!(
            context_window_from_model_usage(
                Some(&mu(json!({
                    "claude-opus-5[1m]": { "contextWindow": 1000000 },
                    "claude-haiku-4-5": { "contextWindow": 200000 }
                }))),
                Some("claude-sonnet-4-5")
            ),
            None
        );
        assert_eq!(context_window_from_model_usage(None, Some("x")), None);
    }

    #[test]
    fn result_accumulates_per_turn_tokens_and_goes_idle() {
        let mut totals = StreamTotals::default();
        let result = |input: u64, output: u64, cost: f64| {
            json!({ "type": "result", "subtype": "success", "is_error": false,
                "total_cost_usd": cost,
                "usage": { "input_tokens": input, "output_tokens": output },
                "modelUsage": { "claude-haiku-4-5-20251001": { "contextWindow": 200000 } } })
        };
        let first = translate(&result(18, 235, 0.013), &mut totals);
        assert_eq!(
            first,
            vec![
                AgentUpdate::Usage {
                    model: None,
                    input_tokens: Some(18),
                    output_tokens: Some(235),
                    cached_input_tokens: None,
                    cost_usd: Some(0.013),
                    context_tokens: None,
                    context_window: Some(200000),
                },
                AgentUpdate::Idle,
            ]
        );
        // Second turn: tokens accumulate (the wire is per-turn), cost is
        // already cumulative and passes through.
        let second = translate(&result(10, 40, 0.019), &mut totals);
        assert_eq!(
            second[0],
            AgentUpdate::Usage {
                model: None,
                input_tokens: Some(28),
                output_tokens: Some(275),
                cached_input_tokens: None,
                cost_usd: Some(0.019),
                context_tokens: None,
                context_window: Some(200000),
            }
        );
    }

    #[test]
    fn result_correlates_active_occupancy_with_its_runtime_window() {
        let mut totals = StreamTotals::default();
        translate(
            &json!({ "type": "system", "subtype": "init", "model": "claude-sonnet-4-5" }),
            &mut totals,
        );
        translate(
            &json!({ "type": "assistant", "message": {
                "model": "claude-sonnet-4-5",
                "content": [],
                "usage": { "input_tokens": 10, "cache_read_input_tokens": 119990,
                           "cache_creation_input_tokens": 0 }
            }}),
            &mut totals,
        );
        let updates = translate(
            &json!({ "type": "result", "subtype": "success", "is_error": false,
                "modelUsage": { "claude-sonnet-4-5": { "contextWindow": 200000 } } }),
            &mut totals,
        );
        assert!(updates.iter().any(|u| matches!(
            u,
            AgentUpdate::Usage {
                context_tokens: Some(120_000),
                context_window: Some(200_000),
                ..
            }
        )));
        assert_eq!(
            totals.context_tokens, None,
            "a new turn needs a new correlated occupancy"
        );
    }

    #[test]
    fn model_switch_keeps_claude_display_fenced_until_successor_result_pair() {
        fn apply_frame(
            store: &SessionStore,
            conv: &ConversationStore,
            totals: &mut StreamTotals,
            mode: &mut SessionMode,
            acc: &mut UsageAcc,
            frame: Value,
        ) {
            apply_updates(
                store,
                conv,
                "claude-switch",
                translate(&frame, totals),
                mode,
                acc,
            );
        }

        let store = SessionStore::new();
        store.register_managed("claude-switch", "/tmp", "claude");
        store.set_transport("claude-switch", crate::session::state::Transport::Stream);
        let conv = ConversationStore::new();
        let mut totals = StreamTotals::default();
        let mut mode = SessionMode::Input;
        let mut acc = UsageAcc::new();

        apply_frame(
            &store,
            &conv,
            &mut totals,
            &mut mode,
            &mut acc,
            json!({ "type": "system", "subtype": "init", "model": "claude-sonnet-4-5" }),
        );
        apply_frame(
            &store,
            &conv,
            &mut totals,
            &mut mode,
            &mut acc,
            json!({ "type": "assistant", "message": {
                "model": "claude-sonnet-4-5", "content": [],
                "usage": { "input_tokens": 20_000, "cache_read_input_tokens": 160_000,
                           "cache_creation_input_tokens": 0 }
            }}),
        );
        apply_frame(
            &store,
            &conv,
            &mut totals,
            &mut mode,
            &mut acc,
            json!({ "type": "result", "subtype": "success", "is_error": false,
                "total_cost_usd": 4.25,
                "usage": { "input_tokens": 100, "output_tokens": 20 },
                "modelUsage": { "claude-sonnet-4-5": { "contextWindow": 200_000 } }
            }),
        );
        let predecessor = store.get("claude-switch").unwrap().status_line.unwrap();
        assert_eq!(predecessor.context_window_size, Some(200_000));
        assert_eq!(predecessor.context_used_pct, Some(90.0));
        assert_eq!(predecessor.cost_usd, Some(4.25));
        assert_eq!(predecessor.context_health.unwrap().used_tokens, 180_000);

        let selection =
            crate::session::windows::normalize_persisted_model_selection("opus[1m]").unwrap();
        store.accept_requested_model_selection("claude-switch", &selection);
        let successor_epoch = store.get("claude-switch").unwrap().context_telemetry_epoch;

        // These are real claude_stream rate-limit frames. Each makes UsageAcc
        // publish another status tick carrying its cached predecessor display
        // pair. Five ticks cross the old three-frame model-fence boundary.
        for tick in 1..=5 {
            apply_frame(
                &store,
                &conv,
                &mut totals,
                &mut mode,
                &mut acc,
                json!({ "type": "rate_limit_event", "rate_limit_info": {
                    "status": "allowed", "rateLimitType": "five_hour",
                    "utilization": 10.0 + tick as f64
                }}),
            );
            let line = store.get("claude-switch").unwrap().status_line.unwrap();
            assert!(
                line.context_used_pct.is_none(),
                "tick {tick} leaked predecessor numerator"
            );
            assert!(
                line.context_window_size.is_none(),
                "tick {tick} leaked predecessor window"
            );
            assert!(
                line.context_health.is_none(),
                "tick {tick} laundered predecessor health"
            );
            assert_eq!(
                line.cost_usd,
                Some(4.25),
                "billing was suppressed at tick {tick}"
            );
            assert_eq!(line.five_hour_pct, Some(10.0 + tick as f64));
        }

        // Even a newly received, internally correlated predecessor result pair
        // cannot satisfy the successor's 1M confirmation fence. Its billing is
        // still current and must continue to land.
        apply_frame(
            &store,
            &conv,
            &mut totals,
            &mut mode,
            &mut acc,
            json!({ "type": "assistant", "message": {
                "model": "claude-sonnet-4-5", "content": [],
                "usage": { "input_tokens": 30_000, "cache_read_input_tokens": 160_000,
                           "cache_creation_input_tokens": 0 }
            }}),
        );
        apply_frame(
            &store,
            &conv,
            &mut totals,
            &mut mode,
            &mut acc,
            json!({ "type": "result", "subtype": "success", "is_error": false,
                "total_cost_usd": 5.0,
                "usage": { "input_tokens": 50, "output_tokens": 10 },
                "modelUsage": { "claude-sonnet-4-5": { "contextWindow": 200_000 } }
            }),
        );
        let stale_result = store.get("claude-switch").unwrap().status_line.unwrap();
        assert!(stale_result.context_used_pct.is_none());
        assert!(stale_result.context_window_size.is_none());
        assert!(stale_result.context_health.is_none());
        assert_eq!(stale_result.cost_usd, Some(5.0));

        // A successor model identity plus the result's correlated 250K/1M pair
        // is the first evidence allowed to release the display and health.
        apply_frame(
            &store,
            &conv,
            &mut totals,
            &mut mode,
            &mut acc,
            json!({ "type": "stream_event", "event": {
                "type": "message_start", "message": { "model": "claude-opus-4-6" }
            }}),
        );
        apply_frame(
            &store,
            &conv,
            &mut totals,
            &mut mode,
            &mut acc,
            json!({ "type": "assistant", "message": {
                "model": "claude-opus-4-6", "content": [],
                "usage": { "input_tokens": 50_000, "cache_read_input_tokens": 200_000,
                           "cache_creation_input_tokens": 0 }
            }}),
        );
        let numerator_only = store.get("claude-switch").unwrap().status_line.unwrap();
        assert!(
            numerator_only.context_used_pct.is_none(),
            "fresh successor numerator was divided by the cached predecessor window"
        );
        assert!(numerator_only.context_window_size.is_none());
        assert!(numerator_only.context_health.is_none());
        assert_eq!(numerator_only.cost_usd, Some(5.0));
        apply_frame(
            &store,
            &conv,
            &mut totals,
            &mut mode,
            &mut acc,
            json!({ "type": "result", "subtype": "success", "is_error": false,
                "total_cost_usd": 6.5,
                "usage": { "input_tokens": 60, "output_tokens": 15 },
                "modelUsage": { "claude-opus-4-6": { "contextWindow": 1_000_000 } }
            }),
        );
        let successor = store.get("claude-switch").unwrap().status_line.unwrap();
        assert_eq!(successor.model_display.as_deref(), Some("claude-opus-4-6"));
        assert_eq!(successor.context_window_size, Some(1_000_000));
        assert_eq!(successor.context_used_pct, Some(25.0));
        assert_eq!(successor.cost_usd, Some(6.5));
        let health = successor
            .context_health
            .expect("successor pair publishes health");
        assert_eq!(health.used_tokens, 250_000);
        assert_eq!(health.window_tokens, 1_000_000);
        assert_eq!(health.provider, "claude");
        assert_eq!(health.epoch, successor_epoch);
    }

    #[test]
    fn error_result_surfaces_except_user_interrupts() {
        // A real failure surfaces.
        let updates = t(
            json!({ "type": "result", "subtype": "error_during_execution",
            "is_error": true, "errors": ["boom"] }),
        );
        assert!(updates.contains(&AgentUpdate::Error("boom".into())));
        assert!(updates.contains(&AgentUpdate::Idle));
        // The user's own interrupt is not an error (verified wire:
        // `terminal_reason: "aborted_streaming"`).
        let updates = t(
            json!({ "type": "result", "subtype": "error_during_execution",
            "is_error": true, "terminal_reason": "aborted_streaming",
            "errors": ["[ede_diagnostic] …"] }),
        );
        assert!(!updates.iter().any(|u| matches!(u, AgentUpdate::Error(_))));
        assert!(updates.contains(&AgentUpdate::Idle));
    }

    #[test]
    fn rate_limit_event_buckets_by_window_type() {
        let updates = t(json!({ "type": "rate_limit_event", "rate_limit_info": {
            "status": "allowed", "resetsAt": 1783314600, "rateLimitType": "five_hour",
            "utilization": 19.0 } }));
        assert!(updates.contains(&AgentUpdate::RateLimits {
            five_hour_pct: Some(19.0),
            five_hour_resets_at: Some(1783314600),
            // The event names the window; the daemon stamps how long it is.
            five_hour_window_minutes: Some(300),
            seven_day_pct: None,
            seven_day_resets_at: None,
            seven_day_window_minutes: None,
            monthly_pct: None,
            monthly_resets_at: None,
            monthly_window_minutes: None,
        }));
        let updates = t(json!({ "type": "rate_limit_event", "rate_limit_info": {
            "status": "allowed", "resetsAt": 1783914600, "rateLimitType": "seven_day_sonnet",
            "utilization": 3.0 } }));
        assert!(updates.contains(&AgentUpdate::RateLimits {
            five_hour_pct: None,
            five_hour_resets_at: None,
            five_hour_window_minutes: None,
            seven_day_pct: Some(3.0),
            seven_day_resets_at: Some(1783914600),
            seven_day_window_minutes: Some(10_080),
            monthly_pct: None,
            monthly_resets_at: None,
            monthly_window_minutes: None,
        }));
        // `overage` is the monthly window — it must land in `monthly_*`, never
        // in the 5h fields (the bug this parser rewrite fixes).
        let updates = t(json!({ "type": "rate_limit_event", "rate_limit_info": {
            "status": "allowed_warning", "resetsAt": 1785000000, "rateLimitType": "overage",
            "utilization": 61.0 } }));
        assert!(updates.contains(&AgentUpdate::RateLimits {
            five_hour_pct: None,
            five_hour_resets_at: None,
            five_hour_window_minutes: None,
            seven_day_pct: None,
            seven_day_resets_at: None,
            seven_day_window_minutes: None,
            monthly_pct: Some(61.0),
            monthly_resets_at: Some(1785000000),
            // A calendar month has no fixed length, so none is claimed.
            monthly_window_minutes: None,
        }));
    }

    #[test]
    fn rate_limit_event_emits_status_and_warning() {
        // A comfortable window: no warning, no overage flag (real-world shape
        // captured from the CLI — reset present, utilization absent).
        let updates = t(json!({ "type": "rate_limit_event", "rate_limit_info": {
            "status": "allowed", "resetsAt": 1783571400, "rateLimitType": "five_hour",
            "overageStatus": "rejected", "overageDisabledReason": "out_of_credits" } }));
        assert!(updates.contains(&AgentUpdate::RateLimitStatus {
            warning: None,
            out_of_credits: Some(true),
        }));

        // Threshold crossed → a human warning naming the window + %.
        let updates = t(json!({ "type": "rate_limit_event", "rate_limit_info": {
            "status": "allowed_warning", "resetsAt": 1783314600, "rateLimitType": "five_hour",
            "utilization": 92.0 } }));
        let warned = updates.iter().any(|u| {
            matches!(u,
            AgentUpdate::RateLimitStatus { warning: Some(w), .. }
            if w.contains("5-hour") && w.contains("92%"))
        });
        assert!(warned, "expected a 5-hour warning at 92%");
    }

    #[test]
    fn init_frame_yields_capabilities() {
        let updates = t(json!({ "type": "system", "subtype": "init",
            "model": "claude-opus-4-8",
            "output_style": "default", "apiKeySource": "none",
            "fast_mode_state": { "enabled": true },
            "mcp_servers": { "workspacer": {}, "linear": {} },
            "skills": ["a", "b", "c"],
            "plugins": [],
            "agents": { "reviewer": {} },
            "memory_paths": ["~/CLAUDE.md"] }));
        let caps = updates.iter().find_map(|u| match u {
            AgentUpdate::Capabilities(c) => Some(c.clone()),
            _ => None,
        });
        let caps = caps.expect("init should emit capabilities");
        assert_eq!(caps.fast_mode, Some(true));
        assert_eq!(caps.output_style.as_deref(), Some("default"));
        assert_eq!(caps.mcp_servers, 2);
        assert_eq!(caps.skills, 3);
        assert_eq!(caps.plugins, 0);
        assert_eq!(caps.agents, 1);
        assert_eq!(caps.memory_files, 1);
    }

    #[test]
    fn sent_slash_text_becomes_command_item_only_for_known_commands() {
        let mut acc = UsageAcc::default();
        // Before init reports capabilities: everything is prose.
        assert!(slash_command_send_item("/context", &acc).is_none());

        let caps = Capabilities {
            inventory: Some(ContextInventory {
                slash_commands: vec!["context".into(), "btw".into()],
                ..Default::default()
            }),
            ..Default::default()
        };
        acc.capabilities = Some(caps);

        match slash_command_send_item("/btw is this ready?", &acc) {
            Some(ConversationItem::SlashCommand { name, args, .. }) => {
                assert_eq!(name, "btw");
                assert_eq!(args.as_deref(), Some("is this ready?"));
            }
            other => panic!("expected SlashCommand, got {other:?}"),
        }
        match slash_command_send_item("/context", &acc) {
            Some(ConversationItem::SlashCommand { name, args, .. }) => {
                assert_eq!(name, "context");
                assert!(args.is_none());
            }
            other => panic!("expected SlashCommand, got {other:?}"),
        }
        // Unknown command / plain prose / bare slash stay user messages.
        assert!(slash_command_send_item("/notacommand hi", &acc).is_none());
        assert!(slash_command_send_item("deploy /context please", &acc).is_none());
        assert!(slash_command_send_item("/", &acc).is_none());
    }

    #[test]
    fn mcp_prompt_sent_before_the_first_init_echoes_as_a_command() {
        // CLI 2.1.332 sends `commands_changed` (MCP prompts included) after
        // `initialize`, but its first init frame only once a message arrives:
        // the catalog is what knows `/mcp__demo__greet` is a command then.
        let frame = json!({ "type": "system", "subtype": "commands_changed",
            "commands": [{ "name": "demo:greet (MCP)", "description": "Greet someone by name", "argumentHint": "" }],
            "session_id": "s", "uuid": "u" });
        let updates = t(frame);
        assert!(
            matches!(&updates[..], [AgentUpdate::CommandCatalog(c)] if c.as_array().is_some_and(|c| c.len() == 1))
        );
        assert!(t(json!({ "type": "system", "subtype": "commands_changed" })).is_empty());

        let mut acc = UsageAcc::default();
        let AgentUpdate::CommandCatalog(commands) = &updates[0] else {
            unreachable!()
        };
        acc.command_catalog = crate::session::slash_commands::claude_catalog(commands, &[]);
        match slash_command_send_item("/mcp__demo__greet Bob cheerful", &acc) {
            Some(ConversationItem::SlashCommand { name, args, .. }) => {
                assert_eq!(name, "mcp__demo__greet");
                assert_eq!(args.as_deref(), Some("Bob cheerful"));
            }
            other => panic!("expected SlashCommand, got {other:?}"),
        }
        assert!(slash_command_send_item("/mcp__demo__other", &acc).is_none());
    }

    #[test]
    fn init_frame_yields_itemized_inventory() {
        // Field shapes verified against a real CLI 2.1.204 init frame.
        let inv = inventory_from_init(&json!({
            "type": "system", "subtype": "init", "cwd": "/tmp",
            "tools": ["Task", "Bash", "Read"],
            "mcp_servers": [
                { "name": "Neon", "status": "pending" },
                { "name": "posthog", "status": "connected" }
            ],
            "slash_commands": ["verify", "code-review"],
            "agents": ["claude", "Explore"],
            "skills": ["verify", "dataviz"],
            "plugins": [{ "name": "rust-analyzer-lsp",
                          "path": "/home/u/.claude/plugins/cache/rust-analyzer-lsp/1.0.0",
                          "source": "rust-analyzer-lsp@claude-plugins-official" }],
            "memory_paths": { "auto": "/home/u/.claude/projects/-tmp/memory/" },
            "claude_code_version": "2.1.204"
        }));
        assert_eq!(inv.mcp_servers.len(), 2);
        assert_eq!(inv.mcp_servers[0].name, "Neon");
        assert_eq!(inv.mcp_servers[0].status.as_deref(), Some("pending"));
        assert_eq!(inv.tools, vec!["Task", "Bash", "Read"]);
        assert_eq!(inv.slash_commands.len(), 2);
        assert_eq!(inv.agents.len(), 2);
        assert_eq!(inv.skills[1].name, "dataviz");
        assert_eq!(
            inv.plugins[0].source.as_deref(),
            Some("rust-analyzer-lsp@claude-plugins-official")
        );
        assert!(inv.plugins[0].path.as_deref().unwrap().ends_with("1.0.0"));
        assert_eq!(inv.memory_files.len(), 1);
        assert_eq!(inv.memory_files[0].name, "auto");
        assert_eq!(
            inv.memory_files[0].path.as_deref(),
            Some("/home/u/.claude/projects/-tmp/memory/")
        );
        assert_eq!(inv.claude_code_version.as_deref(), Some("2.1.204"));
    }

    #[test]
    fn inventory_tolerates_legacy_map_shapes() {
        // Older frames shaped mcp_servers/agents as name-keyed maps and
        // memory_paths as a plain list.
        let inv = inventory_from_init(&json!({
            "mcp_servers": { "workspacer": {}, "linear": {} },
            "agents": { "reviewer": {} },
            "memory_paths": ["/home/u/CLAUDE.md"]
        }));
        let mut names: Vec<&str> = inv.mcp_servers.iter().map(|i| i.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, vec!["linear", "workspacer"]);
        assert_eq!(inv.agents[0].name, "reviewer");
        assert_eq!(inv.memory_files[0].name, "CLAUDE.md");
        assert_eq!(
            inv.memory_files[0].path.as_deref(),
            Some("/home/u/CLAUDE.md")
        );
    }

    #[test]
    fn enrich_expands_memory_dir_and_sizes_files() {
        let dir = std::env::temp_dir().join(format!("wks-inv-test-{}", std::process::id()));
        let sub = dir.join("nested");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(dir.join("MEMORY.md"), "x".repeat(400)).unwrap();
        std::fs::write(sub.join("fact.md"), "y".repeat(41)).unwrap();

        let mut caps = Capabilities {
            inventory: Some(ContextInventory {
                memory_files: vec![ContextItem {
                    name: "auto".into(),
                    path: Some(dir.to_string_lossy().into_owned()),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        enrich_inventory(&mut caps, None);
        let files = &caps.inventory.as_ref().unwrap().memory_files;
        assert_eq!(files.len(), 2, "dir should expand to the files inside");
        let index = files.iter().find(|f| f.name == "MEMORY.md").unwrap();
        assert_eq!(index.bytes, Some(400));
        assert_eq!(index.est_tokens, Some(100));
        assert_eq!(index.source.as_deref(), Some("auto"));
        let nested = files.iter().find(|f| f.name.contains("fact.md")).unwrap();
        assert_eq!(nested.est_tokens, Some(11)); // ceil(41/4)
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A throwaway project root that cleans itself up — the suite shares a
    /// quota'd /tmp with every other one, so a leaked mkdtemp is everyone's
    /// problem.
    struct TempProject(std::path::PathBuf);
    impl TempProject {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "wks-skills-{}-{}-{:?}",
                tag,
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        /// Write a file, creating its parents. Path is relative to the root.
        fn write(&self, rel: &str, contents: &str) {
            let full = self.0.join(rel);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, contents).unwrap();
        }
        fn cwd(&self) -> &str {
            self.0.to_str().unwrap()
        }
    }
    impl Drop for TempProject {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn inventory_caps(inv: ContextInventory) -> Capabilities {
        Capabilities {
            inventory: Some(inv),
            ..Default::default()
        }
    }

    fn named(names: &[&str]) -> Vec<ContextItem> {
        names
            .iter()
            .map(|n| ContextItem {
                name: (*n).to_string(),
                ..Default::default()
            })
            .collect()
    }

    #[test]
    fn enrich_resolves_project_skill_and_labels_the_rest_builtin() {
        let p = TempProject::new("proj");
        // The names are deliberately not real skill names: enrichment also walks
        // the developer's own ~/.claude while this runs, and a name like
        // "dataviz" would resolve there.
        p.write(
            ".claude/skills/wks-fixture-skill/SKILL.md",
            "---\nname: wks-fixture-skill\ndescription: Fixture skill for the enrichment test.\n---\n\nbody\n",
        );
        // A plugin-style slash command, which the init frame reports in `skills`
        // too — the leg that resolved nowhere before.
        p.write(
            ".claude/commands/wks-fixture-command.md",
            "---\ndescription: Fixture command.\n---\n\nrun it\n",
        );
        p.write(
            ".claude/agents/wks-fixture-agent.md",
            "---\nname: wks-fixture-agent\ndescription: Fixture agent.\n---\n\nyou are\n",
        );

        let mut caps = inventory_caps(ContextInventory {
            skills: named(&[
                "wks-fixture-skill",
                "wks-fixture-command",
                "wks-fixture-absent",
            ]),
            agents: named(&["wks-fixture-agent", "wks-fixture-absent-agent"]),
            ..Default::default()
        });
        enrich_inventory(&mut caps, Some(p.cwd()));
        let inv = caps.inventory.unwrap();

        let skill = &inv.skills[0];
        assert!(skill.path.as_deref().unwrap().ends_with("SKILL.md"));
        assert_eq!(skill.source.as_deref(), Some("project"));
        assert_eq!(
            skill.description.as_deref(),
            Some("Fixture skill for the enrichment test.")
        );
        assert!(skill.est_tokens.is_some(), "a resolved skill is sized");

        let command = &inv.skills[1];
        assert!(
            command
                .path
                .as_deref()
                .unwrap()
                .ends_with("wks-fixture-command.md"),
            "a skill that is really a slash command still resolves"
        );
        assert_eq!(command.description.as_deref(), Some("Fixture command."));

        // The whole point: "no file" is an ANSWER, not a blank row.
        let builtin = &inv.skills[2];
        assert_eq!(builtin.source.as_deref(), Some("built-in"));
        assert!(builtin.path.is_none());
        assert!(builtin.description.is_none());

        assert_eq!(inv.agents[0].source.as_deref(), Some("project"));
        assert_eq!(inv.agents[0].description.as_deref(), Some("Fixture agent."));
        assert_eq!(inv.agents[1].source.as_deref(), Some("built-in"));
    }

    #[test]
    fn frontmatter_description_reads_both_yaml_shapes() {
        let p = TempProject::new("fm");

        p.write(
            "scalar.md",
            "---\nname: a\ndescription: One line.\n---\nbody",
        );
        assert_eq!(
            frontmatter_description(&p.0.join("scalar.md")).as_deref(),
            Some("One line.")
        );

        // The folded-block shape ~/.claude/skills/omarchy/SKILL.md actually uses.
        p.write(
            "folded.md",
            "---\nname: a\ndescription: >\n  First part of it.\n  Second part of it.\nmetadata: x\n---\nbody",
        );
        assert_eq!(
            frontmatter_description(&p.0.join("folded.md")).as_deref(),
            Some("First part of it. Second part of it."),
            "continuation lines fold into one line, and the next key ends it"
        );

        p.write("quoted.md", "---\ndescription: \"Quoted.\"\n---\nbody");
        assert_eq!(
            frontmatter_description(&p.0.join("quoted.md")).as_deref(),
            Some("Quoted.")
        );

        p.write("none.md", "---\nname: a\n---\nbody");
        assert!(frontmatter_description(&p.0.join("none.md")).is_none());

        p.write("nofm.md", "# Just a heading\ndescription: not frontmatter");
        assert!(
            frontmatter_description(&p.0.join("nofm.md")).is_none(),
            "a body line that looks like a key is not frontmatter"
        );
    }

    #[test]
    fn long_description_is_clamped_on_a_char_boundary() {
        // A multi-byte char straddling the cut is what a byte-slice truncation
        // panics on; skill descriptions are prose and routinely contain them.
        let long = "é".repeat(MAX_DESCRIPTION_CHARS + 50);
        let out = clamp_description(&long).unwrap();
        assert_eq!(out.chars().count(), MAX_DESCRIPTION_CHARS + 1); // + the ellipsis
        assert!(out.ends_with('…'));
        assert!(clamp_description("   ").is_none());
    }

    #[test]
    fn unknown_event_is_ignored() {
        assert!(t(json!({ "type": "tool_progress", "x": 1 })).is_empty());
        assert!(t(json!({ "type": "system", "subtype": "hook_started" })).is_empty());
    }

    #[test]
    fn answered_input_maps_options_and_free_text() {
        let input = json!({ "questions": [
            { "question": "Pick a color", "options": [ { "label": "Red" }, { "label": "Blue" } ] },
            { "question": "Name it", "options": [] }
        ]});
        // 1-indexed option pick resolves to the option label; free text
        // passes through (verified answered shape: `answers: {question → label}`).
        let out = answered_input(
            &input,
            &ManagedAnswer {
                option: None,
                text: None,
                answers: Some(vec!["2".into(), "sparkles".into()]),
                answer_kinds: None,
                request_id: None,
            },
        );
        assert_eq!(out["answers"]["Pick a color"], "Blue");
        assert_eq!(out["answers"]["Name it"], "sparkles");
        // The original questions are preserved (updatedInput must satisfy the
        // tool's input schema).
        assert_eq!(out["questions"], input["questions"]);

        // Single `option` answers the first (or only) question.
        let out = answered_input(
            &input,
            &ManagedAnswer {
                option: Some(1),
                text: None,
                answers: None,
                answer_kinds: None,
                request_id: None,
            },
        );
        assert_eq!(out["answers"]["Pick a color"], "Red");

        // Free `text` likewise.
        let out = answered_input(
            &input,
            &ManagedAnswer {
                option: None,
                text: Some("Chartreuse".into()),
                answers: None,
                answer_kinds: None,
                request_id: None,
            },
        );
        assert_eq!(out["answers"]["Pick a color"], "Chartreuse");
    }

    #[test]
    fn answered_input_honors_answer_kinds_for_numeric_free_text() {
        // A multi-question set where q1 has ≥3 options, so the free-text answer
        // "3" is ALSO a valid option index. With `answer_kinds = [text, option]`
        // the literal "3" must stay "3" (kind=text, no remap) while q2's "2"
        // still resolves to its label (kind=option).
        let input = json!({ "questions": [
            { "question": "Lucky number?",
              "options": [ { "label": "One" }, { "label": "Two" }, { "label": "Three" } ] },
            { "question": "Pick a color",
              "options": [ { "label": "Red" }, { "label": "Blue" } ] }
        ]});
        let out = answered_input(
            &input,
            &ManagedAnswer {
                option: None,
                text: None,
                answers: Some(vec!["3".into(), "2".into()]),
                answer_kinds: Some(vec!["text".into(), "option".into()]),
                request_id: None,
            },
        );
        // kind=text → literal, NOT options[2].label ("Three").
        assert_eq!(out["answers"]["Lucky number?"], "3");
        // kind=option → digit→label mapping still applies.
        assert_eq!(out["answers"]["Pick a color"], "Blue");
    }

    #[test]
    fn approval_raw_matches_hook_shape() {
        let request = json!({ "subtype": "can_use_tool", "tool_name": "Bash",
            "input": { "command": "rm -rf build" }, "tool_use_id": "tu1",
            "permission_suggestions": [ { "type": "setMode", "mode": "acceptEdits" } ] });
        let raw = approval_raw(&request, "cli-1");
        assert_eq!(raw["tool_name"], "Bash");
        assert_eq!(raw["tool_input"]["command"], "rm -rf build");
        assert_eq!(raw["pending_id"], "cli-1");
        assert_eq!(approval_summary(&request).as_deref(), Some("rm -rf build"));
    }

    fn suggestions() -> Value {
        json!([
            { "type": "addRules", "rules": [ { "toolName": "Bash", "ruleContent": "npm test:*" } ],
              "behavior": "allow", "destination": "localSettings" },
            { "type": "addRules", "rules": [ { "toolName": "Bash" } ], "behavior": "deny", "destination": "session" },
            { "type": "replaceRules", "rules": [ { "toolName": "Bash" } ], "behavior": "allow", "destination": "session" },
            { "type": "setMode", "mode": "acceptEdits", "destination": "session" },
            { "type": "setMode", "mode": "bypassPermissions", "destination": "session" },
            { "type": "setMode", "mode": "auto", "destination": "session" },
            { "type": "setMode", "mode": "dontAsk", "destination": "session" },
            { "type": "setMode", "mode": "plan", "destination": "session" },
            { "type": "addDirectories", "directories": ["/tmp/x"], "destination": "projectSettings" },
            { "type": "removeRules", "rules": [ { "toolName": "Read" } ], "behavior": "allow", "destination": "session" }
        ])
    }

    fn bash_request() -> Value {
        json!({ "subtype": "can_use_tool", "tool_name": "Bash",
            "input": { "command": "npm test" }, "permission_suggestions": suggestions() })
    }

    #[test]
    fn always_options_are_an_allow_list_one_per_suggestion() {
        let raw = approval_raw(&bash_request(), "cli-1");
        // replaceRules, deny rules, removals and every mode but acceptEdits
        // (auto, dontAsk, bypassPermissions, plan) are never offered.
        assert_eq!(
            raw["always_options"],
            json!([
                { "id": "cli-1:0", "label": "Always allow Bash(npm test:*) this session", "scope": "session", "kind": "addRules" },
                { "id": "cli-1:1", "label": "Allow all edits this session", "scope": "session", "kind": "setMode" },
                { "id": "cli-1:2", "label": "Always allow access to /tmp/x this session", "scope": "session", "kind": "addDirectories" }
            ])
        );
        // No suggestions → no options (the card shows no "always" choice).
        let bare = approval_raw(&json!({ "tool_name": "Bash", "input": {} }), "cli-2");
        assert_eq!(bare["always_options"], json!([]));
        // The CLI says this ask must not offer a persistent rule: nothing.
        let mut suppressed = bash_request();
        suppressed["suppress_always_allow_rule"] = json!(true);
        assert_eq!(
            approval_raw(&suppressed, "cli-3")["always_options"],
            json!([])
        );
    }

    fn parked_approval(request: &Value, id: &str) -> ParkedCanUse {
        ParkedCanUse {
            request_id: json!(id),
            input: request["input"].clone(),
            card: Pending::Approval {
                tool: Some("Bash".into()),
                summary: None,
                raw: approval_raw(request, id),
            },
            kind: ParkedKind::Approval,
        }
    }

    fn decide(approve: bool, option: Option<&str>) -> ManagedDecision {
        ManagedDecision {
            approve,
            always_option: option.map(str::to_owned),
            ..ManagedDecision::default()
        }
    }

    #[test]
    fn an_always_option_grants_exactly_that_one_update() {
        let parked = parked_approval(&bash_request(), "cli-1");
        assert_eq!(
            approval_response(&parked, &decide(true, Some("cli-1:0"))),
            Some(json!({
                "behavior": "allow",
                "updatedInput": { "command": "npm test" },
                "updatedPermissions": [
                    { "type": "addRules", "rules": [ { "toolName": "Bash", "ruleContent": "npm test:*" } ],
                      "behavior": "allow", "destination": "session" }
                ],
                "decisionClassification": "user_permanent"
            }))
        );
        assert_eq!(
            approval_response(&parked, &decide(true, Some("cli-1:1"))).unwrap()
                ["updatedPermissions"],
            json!([{ "type": "setMode", "mode": "acceptEdits", "destination": "session" }])
        );
        // A plain yes — and so the legacy `decision:"always"` — is a plain allow.
        assert_eq!(
            approval_response(&parked, &decide(true, None)),
            Some(json!({ "behavior": "allow", "updatedInput": { "command": "npm test" } }))
        );
        // An option this card does not offer (another request's, an index
        // past the end) is refused outright, never widened or narrowed.
        for stale in ["cli-0:0", "cli-1:3", "cli-1", ""] {
            assert_eq!(
                approval_response(&parked, &decide(true, Some(stale))),
                None,
                "{stale:?}"
            );
        }
        // Deny keeps its note.
        let deny = ManagedDecision {
            note: Some("not now".into()),
            ..decide(false, None)
        };
        assert_eq!(
            approval_response(&parked, &deny).unwrap()["message"],
            "The user denied this tool use and said: not now"
        );
    }

    /// Feed lines through `handle_line` with fresh per-test driver state.
    struct Line {
        store: SessionStore,
        conv: ConversationStore,
        out_tx: mpsc::UnboundedSender<Value>,
        out_rx: mpsc::UnboundedReceiver<Value>,
        cur_mode: SessionMode,
        acc: UsageAcc,
        totals: StreamTotals,
        yolo: AtomicBool,
        parked: VecDeque<ParkedCanUse>,
        controls: HashMap<String, PendingControl>,
    }

    impl Line {
        fn new(yolo: bool) -> Self {
            let store = SessionStore::new();
            store.register_managed("sid-e", "/w", "claude");
            let (out_tx, out_rx) = mpsc::unbounded_channel();
            Self {
                store,
                conv: ConversationStore::new(),
                out_tx,
                out_rx,
                cur_mode: SessionMode::Responding,
                acc: UsageAcc::default(),
                totals: StreamTotals::default(),
                yolo: AtomicBool::new(yolo),
                parked: VecDeque::new(),
                controls: HashMap::new(),
            }
        }
        fn feed(&mut self, value: Value) {
            let (mut bg, mut idle) = (false, false);
            handle_line(
                &value,
                &self.store,
                &self.conv,
                "sid-e",
                &self.out_tx,
                &mut self.cur_mode,
                &mut self.acc,
                &mut self.totals,
                &self.yolo,
                &mut self.parked,
                &mut self.controls,
                &mut bg,
                &mut idle,
            );
        }
        fn decide(&mut self, decision: ManagedDecision) -> bool {
            resolve_approval(
                &self.store,
                "sid-e",
                &self.out_tx,
                &mut self.cur_mode,
                &mut self.parked,
                &decision,
            )
        }
        fn answer(&mut self, answer: ManagedAnswer) -> bool {
            resolve_question(
                &self.store,
                &self.conv,
                "sid-e",
                &self.out_tx,
                &mut self.cur_mode,
                &mut self.acc,
                &mut self.parked,
                &answer,
            )
        }
        fn sent(&mut self) -> Vec<Value> {
            std::iter::from_fn(|| self.out_rx.try_recv().ok()).collect()
        }
        fn pending(&self) -> Option<Pending> {
            self.store.get("sid-e").unwrap().pending().cloned()
        }
        fn shown_id(&self) -> Option<String> {
            match self.pending()? {
                Pending::Approval { raw, .. } | Pending::Question { raw, .. } => {
                    raw["pending_id"].as_str().map(str::to_owned)
                }
            }
        }
    }

    fn elicitation_request(id: &str, mut request: Value) -> Value {
        request["subtype"] = json!("elicitation");
        json!({ "type": "control_request", "request_id": id, "request": request })
    }

    fn approval_request(id: &str) -> Value {
        let mut request = bash_request();
        request["tool_use_id"] = json!(format!("tu-{id}"));
        json!({ "type": "control_request", "request_id": id, "request": request })
    }

    fn url_elicitation(id: &str) -> Value {
        elicitation_request(
            id,
            json!({ "mcp_server_name": "auth", "message": "Sign in", "mode": "url",
                    "url": "https://example.test/login", "elicitation_id": "el-1" }),
        )
    }

    fn option(n: u8) -> ManagedAnswer {
        ManagedAnswer {
            option: Some(n),
            ..Default::default()
        }
    }

    /// `control_request` frames captured from the real `claude` 2.1.332 in
    /// stream-json mode (claudemon's argv) when a stdio MCP server sent
    /// `elicitation/create`. Verbatim except the request ids.
    const REAL_FORM_FRAME: &str = r#"{"type":"control_request","request_id":"e69ad6ac-form","request":{"subtype":"elicitation","mcp_server_name":"demo","message":"Pick deployment settings","mode":"form","requested_schema":{"type":"object","properties":{"env":{"type":"string","title":"Environment","enum":["staging","prod"]},"replicas":{"type":"integer","title":"Replicas","minimum":1,"maximum":9},"dry_run":{"type":"boolean","title":"Dry run"},"note":{"type":"string","title":"Note"}},"required":["env","replicas"]},"property_order":["env","replicas","dry_run","note"]}}"#;
    const REAL_URL_FRAME: &str = r#"{"type":"control_request","request_id":"6253c245-url","request":{"subtype":"elicitation","mcp_server_name":"demo","message":"Sign in to Demo","mode":"url","url":"https://example.com/login","elicitation_id":"el-42"}}"#;

    /// The replies must be in the exact shape the real CLI forwards to the
    /// MCP server. Observed against claude 2.1.332: `{"action":"decline"}`
    /// reached the server as `decline`, but `{"action":"decline",
    /// "content":null}` and `{"action":"accept","content":null}` both reached
    /// it as `cancel` — the CLI reads a null `content` as a malformed answer.
    /// So a Decline, and a url card's Open, used to tell the server the user
    /// had dismissed the dialog.
    #[test]
    fn real_cli_elicitation_frames_are_answered_in_the_shape_the_cli_forwards() {
        let mut l = Line::new(false);
        l.feed(serde_json::from_str(REAL_FORM_FRAME).unwrap());
        assert_eq!(l.cur_mode, SessionMode::Question);
        assert_eq!(l.shown_id().as_deref(), Some("e69ad6ac-form"));
        let Some(Pending::Question { questions, .. }) = l.pending() else {
            panic!("expected a question card, got {:?}", l.pending());
        };
        assert_eq!(questions.len(), 5, "four fields, then consent");
        assert!(questions
            .iter()
            .all(|q| q.elicitation.as_deref() == Some("demo")));
        // What the native card sends: labels and typed text, kinds tagged,
        // the optional fields left blank.
        assert!(l.answer(ManagedAnswer {
            answers: Some(vec![
                "prod".into(),
                "3".into(),
                String::new(),
                String::new(),
                "Submit".into(),
            ]),
            answer_kinds: Some(vec![
                "option".into(),
                "text".into(),
                "text".into(),
                "text".into(),
                "option".into(),
            ]),
            request_id: Some("e69ad6ac-form".into()),
            ..Default::default()
        }));
        let sent = l.sent();
        assert_eq!(sent[0]["response"]["request_id"], "e69ad6ac-form");
        // Typed per the schema: the integer is a number, not "3".
        assert_eq!(
            sent[0]["response"]["response"],
            json!({ "action": "accept", "content": { "env": "prod", "replicas": 3 } })
        );

        for (choice, reply) in [
            (1, json!({ "action": "accept" })),
            (2, json!({ "action": "decline" })),
        ] {
            l.feed(serde_json::from_str(REAL_URL_FRAME).unwrap());
            assert!(l.answer(option(choice)));
            let response = l.sent()[0]["response"]["response"].clone();
            assert_eq!(response, reply);
            assert!(
                response.get("content").is_none(),
                "no `content` key at all: the CLI reads null as malformed → cancel"
            );
        }
        // A form declined at the consent question: no content either.
        l.feed(serde_json::from_str(REAL_FORM_FRAME).unwrap());
        assert!(l.answer(ManagedAnswer {
            answers: Some(vec![
                "prod".into(),
                "3".into(),
                "".into(),
                "".into(),
                "Decline".into()
            ]),
            ..Default::default()
        }));
        assert_eq!(
            l.sent()[0]["response"]["response"],
            json!({ "action": "decline" })
        );
    }

    #[test]
    fn a_form_elicitation_parks_as_questions_even_under_yolo() {
        let mut l = Line::new(true);
        l.feed(elicitation_request(
            "cli-e1",
            json!({
                "mcp_server_name": "jira", "message": "Which project?", "mode": "form",
                "requested_schema": { "type": "object", "properties": {
                    "project_key": { "type": "string", "title": "Project key" },
                    "urgent": { "type": "boolean" }
                }, "required": ["project_key"] },
                "property_order": ["urgent", "project_key"]
            }),
        ));
        assert!(l.sent().is_empty(), "never auto-answered, even under yolo");
        assert_eq!(l.cur_mode, SessionMode::Question);
        let Some(Pending::Question { questions, raw }) = l.pending() else {
            panic!("expected a question card, got {:?}", l.pending());
        };
        assert_eq!(raw["mcp_server_name"], "jira");
        assert_eq!(raw["pending_id"], "cli-e1");
        // The server's property order is kept; the consent question closes it.
        let headers: Vec<_> = questions
            .iter()
            .map(|q| q.header.clone().unwrap())
            .collect();
        assert_eq!(headers, ["urgent", "Project key", "jira asks"]);
        assert!(l.answer(ManagedAnswer {
            answers: Some(vec!["2".into(), "DOCS".into(), "Submit".into()]),
            ..Default::default()
        }));
        let sent = l.sent();
        assert_eq!(sent[0]["response"]["request_id"], "cli-e1");
        assert_eq!(
            sent[0]["response"]["response"],
            json!({ "action": "accept", "content": { "urgent": false, "project_key": "DOCS" } })
        );
        assert!(l.pending().is_none());
        assert_eq!(l.cur_mode, SessionMode::Responding);
    }

    #[test]
    fn an_unsupported_elicitation_is_declined_with_a_notice() {
        let mut l = Line::new(false);
        for (id, request) in [
            (
                "cli-e2",
                json!({ "mcp_server_name": "jira", "message": "Nested?",
                    "requested_schema": { "type": "object", "properties": {
                        "who": { "type": "object", "properties": {} } } } }),
            ),
            (
                "cli-e3",
                json!({ "mcp_server_name": "auth", "mode": "url", "message": "x",
                        "url": "file:///etc/passwd" }),
            ),
        ] {
            l.feed(elicitation_request(id, request));
            let sent = l.sent();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0]["response"]["request_id"], id);
            assert_eq!(sent[0]["response"]["subtype"], "success");
            assert_eq!(
                sent[0]["response"]["response"],
                json!({ "action": "decline" })
            );
            assert!(l.parked.is_empty());
        }
        let text = l
            .conv
            .snapshot("sid-e")
            .map(|(_, i)| serde_json::to_string(&i).unwrap())
            .unwrap();
        assert!(text.contains("can't show"), "{text}");
    }

    #[test]
    fn questions_and_elicitations_queue_behind_each_other_never_cancelled() {
        let mut l = Line::new(false);
        l.feed(url_elicitation("cli-e3"));
        let Some(Pending::Question { questions, .. }) = l.pending() else {
            panic!("expected a question card");
        };
        assert_eq!(questions[0].options[0].label, "Open");
        // An AskUserQuestion arriving now queues: nothing is cancelled.
        l.feed(json!({ "type": "control_request", "request_id": "cli-q", "request": {
            "subtype": "can_use_tool", "tool_name": "AskUserQuestion",
            "input": { "questions": [ { "question": "Ok?", "options": [ { "label": "Yes" } ] } ] } } }));
        assert!(l.sent().is_empty(), "the elicitation is not superseded");
        assert_eq!(l.parked.len(), 2);
        assert_eq!(l.shown_id().as_deref(), Some("cli-e3"));
        // An answer naming the queued question (not on screen) is dropped.
        let mut early = option(1);
        early.request_id = Some("cli-q".into());
        assert!(!l.answer(early));
        assert!(l.sent().is_empty());
        // Answering the shown head answers it and shows the next.
        let mut open = option(1);
        open.request_id = Some("cli-e3".into());
        assert!(l.answer(open));
        let sent = l.sent();
        assert_eq!(sent[0]["response"]["request_id"], "cli-e3");
        assert_eq!(
            sent[0]["response"]["response"],
            json!({ "action": "accept" })
        );
        assert_eq!(l.shown_id().as_deref(), Some("cli-q"));
        assert!(l.answer(option(1)));
        assert_eq!(l.sent()[0]["response"]["request_id"], "cli-q");
        assert!(l.pending().is_none());
    }

    #[test]
    fn a_turn_end_cancels_a_parked_elicitation_and_drops_the_rest() {
        let mut l = Line::new(false);
        l.feed(url_elicitation("cli-e1"));
        l.feed(json!({ "type": "control_request", "request_id": "cli-q", "request": {
            "subtype": "can_use_tool", "tool_name": "AskUserQuestion",
            "input": { "questions": [ { "question": "Ok?", "options": [ { "label": "Yes" } ] } ] } } }));
        l.feed(approval_request("cli-a1"));
        assert_eq!(l.parked.len(), 3);
        assert!(l.sent().is_empty());
        l.feed(
            json!({ "type": "result", "subtype": "success", "is_error": false,
                       "result": "done", "usage": { "input_tokens": 1, "output_tokens": 1 } }),
        );
        // The elicitation's MCP server is told nobody answered (`cancel`, the
        // CLI's own value for an abandoned dialog). AskUserQuestion and the
        // approval are dropped silently, as before the queues merged — the
        // CLI has already abandoned them.
        let sent = l.sent();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0]["response"]["request_id"], "cli-e1");
        assert_eq!(
            sent[0]["response"]["response"],
            json!({ "action": "cancel" })
        );
        assert!(l.parked.is_empty());
        assert!(l.pending().is_none(), "the card is cleared");
        assert_eq!(l.cur_mode, SessionMode::Input);
    }

    #[test]
    fn an_elicitation_queued_behind_an_approval_surfaces_once_it_is_decided() {
        let mut l = Line::new(false);
        l.feed(approval_request("cli-a1"));
        l.feed(url_elicitation("cli-e1"));
        assert_eq!(l.cur_mode, SessionMode::Approval);
        assert_eq!(l.shown_id().as_deref(), Some("cli-a1"));
        // An answer while the approval is shown is dropped.
        assert!(!l.answer(option(1)));
        assert!(l.decide(decide(true, None)));
        let sent = l.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["response"]["request_id"], "cli-a1");
        // The elicitation is the card now — never released to Responding
        // while the CLI is still blocked on it.
        assert_eq!(l.cur_mode, SessionMode::Question);
        assert_eq!(l.shown_id().as_deref(), Some("cli-e1"));
        // A decision now (no approval at the head) is dropped.
        assert!(!l.decide(decide(true, None)));
        assert!(l.sent().is_empty());
        assert!(l.answer(option(2)));
        assert_eq!(
            l.sent()[0]["response"]["response"],
            json!({ "action": "decline" })
        );
        assert!(l.pending().is_none());
    }

    #[test]
    fn a_decision_binds_to_the_card_it_names_and_its_option() {
        let mut l = Line::new(false);
        l.feed(approval_request("cli-a1"));
        l.feed(approval_request("cli-a2"));
        // Two clients decide at once, both with an always option of the shown
        // card: the first applies, the second names a card no longer shown.
        let first = ManagedDecision {
            request_id: Some("cli-a1".into()),
            ..decide(true, Some("cli-a1:0"))
        };
        let second = first.clone();
        assert!(l.decide(first));
        assert!(!l.decide(second), "a stale decision never reaches cli-a2");
        let sent = l.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(
            sent[0]["response"]["response"]["updatedPermissions"][0]["rules"][0]["ruleContent"],
            "npm test:*"
        );
        assert_eq!(l.shown_id().as_deref(), Some("cli-a2"));
        // cli-a1's option id cannot grant anything on cli-a2.
        assert!(!l.decide(decide(true, Some("cli-a1:0"))));
        assert!(l.sent().is_empty());
        assert!(l.decide(decide(true, None)));
        assert_eq!(
            l.sent()[0]["response"]["response"],
            json!({ "behavior": "allow", "updatedInput": { "command": "npm test" } })
        );
    }

    #[test]
    fn the_cli_reported_permission_mode_is_mirrored_on_the_session() {
        let mut l = Line::new(false);
        let mode = |l: &Line| l.store.get("sid-e").unwrap().permission_mode;
        assert_eq!(mode(&l), None);
        l.feed(
            json!({ "type": "system", "subtype": "init", "session_id": "x",
                       "permissionMode": "default", "tools": [] }),
        );
        assert_eq!(mode(&l).as_deref(), Some("default"));
        // An "Allow all edits this session" grant flips the CLI's mode, which
        // it reports on its next status frame.
        l.feed(
            json!({ "type": "system", "subtype": "status", "status": null,
                       "permissionMode": "acceptEdits" }),
        );
        assert_eq!(mode(&l).as_deref(), Some("acceptEdits"));
        let wire = serde_json::to_value(l.store.get("sid-e").unwrap()).unwrap();
        assert_eq!(wire["permission_mode"], "acceptEdits");
    }

    #[test]
    fn build_argv_pins_or_resumes() {
        let cfg = SpawnConfig {
            session_id: "sid-1".into(),
            cwd: "/w".into(),
            bin: "claude".into(),
            model: Some("haiku".into()),
            effort: Some("xhigh".into()),
            permission_mode: Some("plan".into()),
            resume: None,
            fork_session: false,
            resume_at: None,
            extra_args: vec!["--fallback-model".into(), "sonnet".into()],
            env: HashMap::new(),
            yolo: true,
            facade: Facade::default(),
        };
        let argv = build_argv(&cfg);
        let joined = argv.join(" ");
        assert!(joined.contains("--print --input-format stream-json --output-format stream-json"));
        assert!(joined.contains("--permission-prompt-tool stdio"));
        assert!(joined.contains("--session-id sid-1"));
        assert!(joined.contains("--model haiku"));
        assert!(joined.contains("--effort xhigh"));
        assert!(joined.contains("--permission-mode plan"));
        assert!(joined.contains("--dangerously-skip-permissions"));
        assert!(joined.ends_with("--fallback-model sonnet"));

        let resumed = build_argv(&SpawnConfig {
            resume: Some("old-id".into()),
            yolo: false,
            model: None,
            permission_mode: None,
            extra_args: vec![],
            ..cfg
        });
        let joined = resumed.join(" ");
        assert!(joined.contains("--resume old-id"));
        assert!(!joined.contains("--session-id"));
        assert!(!joined.contains("--dangerously-skip-permissions"));
        assert!(!joined.contains("--fork-session"));
    }

    /// Every stream session asks the CLI to acknowledge its user messages
    /// (their uuids are what `rewind_files` takes), and a fork resumes the
    /// source into a NEW session pinned to the row id.
    #[test]
    fn argv_replays_user_messages_and_forks_into_the_row_id() {
        let cfg = SpawnConfig {
            session_id: "new-row".into(),
            cwd: "/w".into(),
            bin: "claude".into(),
            model: None,
            effort: None,
            permission_mode: None,
            resume: None,
            fork_session: false,
            resume_at: None,
            extra_args: vec![],
            env: HashMap::new(),
            yolo: false,
            facade: Facade::default(),
        };
        assert!(build_argv(&cfg).contains(&"--replay-user-messages".to_string()));
        let joined = build_argv(&SpawnConfig {
            resume: Some("source".into()),
            fork_session: true,
            resume_at: Some("entry-before".into()),
            ..cfg.clone()
        })
        .join(" ");
        assert!(joined.contains(
            "--resume source --fork-session --session-id new-row --resume-session-at entry-before"
        ));
        // A whole-conversation fork has no cut point.
        let joined = build_argv(&SpawnConfig {
            resume: Some("source".into()),
            fork_session: true,
            ..cfg
        })
        .join(" ");
        assert!(joined.contains("--resume source --fork-session --session-id new-row"));
        assert!(!joined.contains("--resume-session-at"));
    }

    #[test]
    fn parallel_approval_does_not_clobber_a_live_question() {
        // Regression: the assistant emits AskUserQuestion + Bash in one turn.
        // The CLI sends the AskUserQuestion can_use_tool first (session parks a
        // Question), then the Bash can_use_tool. The Bash approval must NOT
        // overwrite the still-open question — otherwise the picker vanishes, the
        // question is never answered, and the CLI turn (hence the session) wedges.
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let sid = "sid-parallel-q";
        store.register_managed(sid, "/w", "claude");

        let (out_tx, _out_rx) = mpsc::unbounded_channel::<Value>();
        let mut cur_mode = SessionMode::Responding;
        let mut acc = UsageAcc::default();
        let mut totals = StreamTotals::default();
        let yolo = AtomicBool::new(false);
        let mut parked: VecDeque<ParkedCanUse> = VecDeque::new();
        let mut pending_controls: HashMap<String, PendingControl> = HashMap::new();
        let mut bg_tasks_active = false;
        let mut idle_suppressed = false;

        // 1) AskUserQuestion arrives → session shows the picker.
        handle_line(
            &json!({ "type": "control_request", "request_id": "cli-q1", "request": {
                "subtype": "can_use_tool", "tool_name": "AskUserQuestion",
                "input": { "questions": [
                    { "question": "Pick a color", "options": [ { "label": "Red" }, { "label": "Blue" } ] }
                ]}
            }}),
            &store,
            &conv,
            sid,
            &out_tx,
            &mut cur_mode,
            &mut acc,
            &mut totals,
            &yolo,
            &mut parked,
            &mut pending_controls,
            &mut bg_tasks_active,
            &mut idle_suppressed,
        );
        assert_eq!(
            cur_mode,
            SessionMode::Question,
            "question should be displayed"
        );
        assert_eq!(parked.len(), 1, "question should be parked");

        // 2) A parallel Bash approval arrives while the question is still open.
        handle_line(
            &json!({ "type": "control_request", "request_id": "cli-b1", "request": {
                "subtype": "can_use_tool", "tool_name": "Bash",
                "input": { "command": "ls" }, "tool_use_id": "tu-b"
            }}),
            &store,
            &conv,
            sid,
            &out_tx,
            &mut cur_mode,
            &mut acc,
            &mut totals,
            &yolo,
            &mut parked,
            &mut pending_controls,
            &mut bg_tasks_active,
            &mut idle_suppressed,
        );

        // The question must survive: the approval parks silently behind it and
        // re-surfaces only once the question is answered (the arx branch).
        assert!(
            matches!(parked[0].kind, ParkedKind::Question),
            "question must stay the head"
        );
        assert_eq!(
            parked.len(),
            2,
            "the Bash approval should be queued behind it, not dropped"
        );
        assert_eq!(
            cur_mode,
            SessionMode::Question,
            "a parallel approval must not overwrite the live question"
        );
        let state = store.get(sid).expect("session state");
        assert_eq!(
            state.mode,
            SessionMode::Question,
            "store's displayed mode must stay Question"
        );
        assert!(
            matches!(state.pending(), Some(Pending::Question { .. })),
            "store's pending slot must still hold the Question, got {:?}",
            state.pending()
        );
    }

    /// The wedge: a `send_message` arriving mid-turn used to call
    /// `set_managed_mode(Responding, None)` unconditionally, wiping the parked
    /// approval card while the CLI stayed blocked on the unanswered
    /// `can_use_tool`. The session then reported `responding` (clients:
    /// "streaming") with `pending: null` forever — the manager could no longer
    /// see that there was anything to answer, and the transcript stopped
    /// growing. Same invariant as
    /// `busy_never_demotes_a_parked_approval_or_question`, fourth site.
    #[test]
    fn a_user_send_never_wipes_a_parked_approval_or_question() {
        for (tool, input) in [
            ("Bash", json!({ "command": "ls" })),
            (
                "AskUserQuestion",
                json!({ "questions": [
                    { "question": "Pick a color", "options": [ { "label": "Red" } ] }
                ]}),
            ),
        ] {
            let store = SessionStore::new();
            let conv = ConversationStore::new();
            let sid = "sid-send-clobber";
            store.register_managed(sid, "/w", "claude");

            let (out_tx, _out_rx) = mpsc::unbounded_channel::<Value>();
            let mut cur_mode = SessionMode::Responding;
            let mut acc = UsageAcc::default();
            let mut totals = StreamTotals::default();
            let yolo = AtomicBool::new(false);
            let mut parked: VecDeque<ParkedCanUse> = VecDeque::new();
            let mut pending_controls: HashMap<String, PendingControl> = HashMap::new();
            let mut bg_tasks_active = false;
            let mut idle_suppressed = false;

            // The CLI blocks on a permission handshake.
            handle_line(
                &json!({ "type": "control_request", "request_id": "cli-1", "request": {
                    "subtype": "can_use_tool", "tool_name": tool,
                    "input": input, "tool_use_id": "tu-1"
                }}),
                &store,
                &conv,
                sid,
                &out_tx,
                &mut cur_mode,
                &mut acc,
                &mut totals,
                &yolo,
                &mut parked,
                &mut pending_controls,
                &mut bg_tasks_active,
                &mut idle_suppressed,
            );
            let parked_mode = cur_mode;
            assert!(
                parked_mode == SessionMode::Approval || parked_mode == SessionMode::Question,
                "{tool} should have parked a block, got {parked_mode:?}"
            );

            // The manager nudges the worker while it is parked.
            note_user_send(&store, sid, &mut cur_mode);

            assert_eq!(
                cur_mode, parked_mode,
                "the driver's own mode tracker must still say the agent is blocked"
            );
            let state = store.get(sid).expect("session state");
            assert_eq!(
                state.mode, parked_mode,
                "a user send must not report work while the CLI is blocked on the user"
            );
            assert!(
                state.pending().is_some(),
                "the pending card must survive — the parked request lives only in this \
                 driver, so without the card nothing can answer it and the session wedges"
            );
        }
    }

    /// The other half of that guard: a send to a genuinely idle session still
    /// flips it to working, so the composer doesn't look dead after a nudge.
    #[test]
    fn a_user_send_to_an_idle_session_still_reports_work() {
        let store = SessionStore::new();
        let sid = "sid-send-idle";
        store.register_managed(sid, "/w", "claude");
        store.set_managed_mode(
            sid,
            SessionMode::Input,
            PendingWrite::Resolve(PendingOwner::Primary),
        );
        let mut cur_mode = SessionMode::Input;

        note_user_send(&store, sid, &mut cur_mode);

        assert_eq!(cur_mode, SessionMode::Responding);
        assert_eq!(
            store.get(sid).expect("session state").mode,
            SessionMode::Responding
        );
    }

    /// The "agent says working when it's not" latch, end to end through
    /// handle_line. A `run_in_background` shell (a dev server, a poll loop)
    /// keeps the CLI's background task set non-empty indefinitely; treating
    /// that as "subagent running" suppressed the Idle of every later
    /// turn-closing `result`, so an idle session claimed Responding for hours
    /// (observed live). Ambient tasks must count on the wire and change
    /// nothing else; only `local_agent` tasks hold busy — and when they drain
    /// with a shell still live (so no trailing `result` ever comes), the
    /// swallowed Idle must be paid immediately.
    #[test]
    fn background_shell_never_latches_responding_and_agent_drain_pays_idle() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let sid = "sid-bg-latch";
        store.register_managed(sid, "/w", "claude");

        let (out_tx, _out_rx) = mpsc::unbounded_channel::<Value>();
        let mut cur_mode = SessionMode::Responding;
        let mut acc = UsageAcc::default();
        let mut totals = StreamTotals::default();
        let yolo = AtomicBool::new(false);
        let mut parked: VecDeque<ParkedCanUse> = VecDeque::new();
        let mut pending_controls: HashMap<String, PendingControl> = HashMap::new();
        let mut bg_tasks_active = false;
        let mut idle_suppressed = false;
        let run = |value: &Value,
                   cur_mode: &mut SessionMode,
                   bg: &mut bool,
                   sup: &mut bool,
                   pa: &mut VecDeque<ParkedCanUse>,
                   pc: &mut HashMap<String, PendingControl>,
                   acc: &mut UsageAcc,
                   totals: &mut StreamTotals| {
            handle_line(
                value, &store, &conv, sid, &out_tx, cur_mode, acc, totals, &yolo, pa, pc, bg, sup,
            );
        };

        // Turn 1: the agent launches a background SHELL mid-turn…
        run(
            &json!({ "type": "system", "subtype": "background_tasks_changed",
                "tasks": [{ "task_id": "sh", "task_type": "local_bash" }] }),
            &mut cur_mode,
            &mut bg_tasks_active,
            &mut idle_suppressed,
            &mut parked,
            &mut pending_controls,
            &mut acc,
            &mut totals,
        );
        assert!(!bg_tasks_active, "a shell must not hold the session busy");
        assert_eq!(
            store.get(sid).unwrap().background_tasks,
            1,
            "…but it must show on the wire"
        );

        // …and the turn ends while the shell lives on: the session must idle.
        run(
            &json!({ "type": "result", "subtype": "success", "is_error": false }),
            &mut cur_mode,
            &mut bg_tasks_active,
            &mut idle_suppressed,
            &mut parked,
            &mut pending_controls,
            &mut acc,
            &mut totals,
        );
        assert_eq!(
            cur_mode,
            SessionMode::Input,
            "turn end with only a background shell live must idle (the latch)"
        );

        // Turn 2: an async SUBAGENT dispatches (shell still live) — busy holds
        // across the dispatch turn's result…
        run(
            &json!({ "type": "system", "subtype": "background_tasks_changed",
                "tasks": [{ "task_id": "sh", "task_type": "local_bash" },
                          { "task_id": "ag", "task_type": "local_agent" }] }),
            &mut cur_mode,
            &mut bg_tasks_active,
            &mut idle_suppressed,
            &mut parked,
            &mut pending_controls,
            &mut acc,
            &mut totals,
        );
        assert!(bg_tasks_active, "a live subagent holds the session busy");
        assert_eq!(cur_mode, SessionMode::Responding);
        run(
            &json!({ "type": "result", "subtype": "success", "is_error": false }),
            &mut cur_mode,
            &mut bg_tasks_active,
            &mut idle_suppressed,
            &mut parked,
            &mut pending_controls,
            &mut acc,
            &mut totals,
        );
        assert_eq!(
            cur_mode,
            SessionMode::Responding,
            "dispatch-turn result must stay busy mid-subagent"
        );
        assert!(idle_suppressed, "the swallowed Idle must be remembered");

        // …and when the subagent drains but the shell remains (so the CLI never
        // empties the set and no trailing result comes), the idle debt is paid.
        run(
            &json!({ "type": "system", "subtype": "background_tasks_changed",
                "tasks": [{ "task_id": "sh", "task_type": "local_bash" }] }),
            &mut cur_mode,
            &mut bg_tasks_active,
            &mut idle_suppressed,
            &mut parked,
            &mut pending_controls,
            &mut acc,
            &mut totals,
        );
        assert_eq!(
            cur_mode,
            SessionMode::Input,
            "subagent drain with a shell still live must pay the suppressed idle"
        );
        assert!(!idle_suppressed);
        assert_eq!(store.get(sid).unwrap().background_tasks, 1);
        assert_eq!(store.get(sid).unwrap().mode, SessionMode::Input);
    }

    /// The other half of the flap, end to end through `handle_line`: a parent
    /// that has delegated to an in-process TEAMMATE must not report finished
    /// on its dispatch turn's `result`. Before `AGENT_TASK_TYPES` this frame
    /// classified as ambient, so the parent idled mid-subagent — and on the
    /// desktop that idle is the working→idle edge that fires the "worker
    /// finished" wake, so the manager was told a still-running worker was done.
    #[test]
    fn teammate_dispatch_result_does_not_idle_the_parent() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let sid = "sid-teammate";
        store.register_managed(sid, "/w", "claude");

        let (out_tx, _out_rx) = mpsc::unbounded_channel::<Value>();
        let mut cur_mode = SessionMode::Responding;
        let mut acc = UsageAcc::default();
        let mut totals = StreamTotals::default();
        let yolo = AtomicBool::new(false);
        let mut pa: VecDeque<ParkedCanUse> = VecDeque::new();
        let mut pc: HashMap<String, PendingControl> = HashMap::new();
        let mut bg = false;
        let mut sup = false;
        let mut feed = |value: Value,
                        cur_mode: &mut SessionMode,
                        bg: &mut bool,
                        sup: &mut bool,
                        acc: &mut UsageAcc,
                        totals: &mut StreamTotals| {
            handle_line(
                &value, &store, &conv, sid, &out_tx, cur_mode, acc, totals, &yolo, &mut pa,
                &mut pc, bg, sup,
            );
        };

        feed(
            json!({ "type": "system", "subtype": "background_tasks_changed",
                "tasks": [{ "task_id": "tm", "task_type": "in_process_teammate" }] }),
            &mut cur_mode,
            &mut bg,
            &mut sup,
            &mut acc,
            &mut totals,
        );
        assert!(bg, "a live teammate holds the parent busy");

        feed(
            json!({ "type": "result", "subtype": "success", "is_error": false }),
            &mut cur_mode,
            &mut bg,
            &mut sup,
            &mut acc,
            &mut totals,
        );
        assert_eq!(
            cur_mode,
            SessionMode::Responding,
            "the dispatch result must not idle a parent whose teammate is still working"
        );
        assert!(sup, "the swallowed Idle must be remembered for the drain");

        // The teammate drains: the real idle rides in.
        feed(
            json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": [] }),
            &mut cur_mode,
            &mut bg,
            &mut sup,
            &mut acc,
            &mut totals,
        );
        assert_eq!(
            cur_mode,
            SessionMode::Input,
            "drain pays the suppressed idle"
        );
        assert_eq!(store.get(sid).unwrap().background_tasks, 0);
    }

    /// A scratch directory that removes itself, so a panicking test leaves
    /// nothing behind in /tmp (a per-user-quota tmpfs on this project's
    /// machines — see `crate::testtmp`).
    #[cfg(unix)]
    struct ScratchDir(std::path::PathBuf);

    #[cfg(unix)]
    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A stand-in `claude` that speaks the exact headless stream-json control
    /// protocol `run_session` drives: it blocks on a `can_use_tool` permission
    /// handshake for the first user message, acknowledges any later message
    /// while still blocked (a real CLI keeps streaming liveness frames), and
    /// only closes the turn once it receives the `control_response`.
    ///
    /// A shell script rather than a mock: the point of this test is that the
    /// wedge is unreachable through real pipes, a real child process and the
    /// real driver loop, not that a hand-fed `handle_line` behaves.
    #[cfg(unix)]
    fn write_blocking_stub(dir: &std::path::Path) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("stub-claude");
        std::fs::write(
            &path,
            r#"#!/bin/sh
# Ignores argv (build_argv's flags are exercised by their own tests).
asked=0
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      if [ "$asked" = 0 ]; then
        asked=1
        # Block on a permission handshake, exactly as the CLI does for a tool
        # call outside the allowed working directories.
        printf '%s\n' '{"type":"control_request","request_id":"cli-1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls /"},"tool_use_id":"tu-1"}}'
      else
        # A nudge arriving mid-block. The CLI is still waiting on the
        # unanswered request, but it keeps emitting liveness frames.
        printf '%s\n' '{"type":"system","subtype":"status","status":"requesting"}'
        printf '%s\n' '{"type":"stream_event","event":{"type":"message_start","message":{"role":"assistant"}}}'
        printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"ack-nudge"}}}'
      fi
      ;;
    *'"subtype":"success"'*)
      # The approval came back — the turn can finish.
      printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"done","duration_ms":1,"usage":{"input_tokens":1,"output_tokens":1},"total_cost_usd":0.01}'
      ;;
  esac
done
"#,
        )
        .expect("writing the stub CLI");
        let mut perms = std::fs::metadata(&path)
            .expect("stub metadata")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).expect("chmod the stub CLI");
        path
    }

    /// Poll `cond` until it holds or the deadline passes. Returns whether it
    /// held, so callers assert with their own message.
    #[cfg(unix)]
    async fn settles(mut cond: impl FnMut() -> bool) -> bool {
        for _ in 0..600 {
            if cond() {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        cond()
    }

    /// **The wedge, end to end.** Everything above this is a unit test over
    /// `handle_line`; this drives a real child process over real pipes through
    /// the real `run_session` loop, and reaches it through the same two public
    /// store entry points the daemon's HTTP handlers use (`submit_message` for
    /// `POST /message`, `submit_managed_decision` for `POST /approve`). The
    /// only stand-in is the `claude` binary itself.
    ///
    /// The sequence that cost this project four worker sessions:
    ///   1. the CLI blocks on `can_use_tool` — the session parks an approval;
    ///   2. a manager nudges the worker mid-block (`POST /message`);
    ///   3. the CLI, still blocked, streams liveness frames.
    ///
    /// Either (2) or (3) used to write `Responding`/`pending: null`. The card
    /// only ever existed inside this driver, so once it was gone nothing could
    /// answer the CLI: the worker reported "streaming" forever and its
    /// transcript stopped growing. The approval must survive both, and must
    /// still be answerable afterwards.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_blocked_session_survives_a_nudge_and_is_still_answerable() {
        let dir = ScratchDir(
            std::env::temp_dir().join(format!("claudemon-e2e-{}", uuid::Uuid::new_v4())),
        );
        std::fs::create_dir_all(&dir.0).expect("scratch dir");
        let bin = write_blocking_stub(&dir.0);

        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let sid = "e2e-blocked";
        // Exactly what `daemon::spawn` does before handing over to the driver.
        store.register_managed(sid, &dir.0.to_string_lossy(), "claude");
        store.set_transport(sid, crate::session::state::Transport::Stream);
        spawn_session(
            store.clone(),
            conv.clone(),
            SpawnConfig {
                session_id: sid.to_string(),
                cwd: dir.0.to_string_lossy().to_string(),
                bin: bin.to_string_lossy().to_string(),
                model: None,
                effort: None,
                permission_mode: None,
                resume: None,
                fork_session: false,
                resume_at: None,
                extra_args: vec![],
                env: HashMap::new(),
                yolo: false,
                facade: Facade::default(),
            },
        );

        assert!(
            settles(|| store.is_managed(sid)).await,
            "the driver never registered its input channel"
        );
        assert!(
            matches!(
                store.submit_message(sid, "read something".into()),
                crate::session::MessageOutcome::Sent
            ),
            "the first prompt should reach the driver"
        );

        // 1. The CLI blocks on the permission handshake.
        assert!(
            settles(|| store
                .get(sid)
                .is_some_and(|s| s.mode == SessionMode::Approval))
            .await,
            "the can_use_tool frame should have parked an approval, got {:?}",
            store.get(sid).map(|s| s.mode)
        );
        assert!(
            store.get(sid).is_some_and(|s| s.pending().is_some()),
            "a parked approval must carry the card that answers it"
        );

        // 2. A manager nudges the blocked worker, and 3. the CLI answers with
        // liveness frames while still blocked. The ack is the observable that
        // the driver has fully processed both.
        assert!(
            matches!(
                store.submit_message(sid, "any update?".into()),
                crate::session::MessageOutcome::Sent
            ),
            "the nudge should reach the driver"
        );
        assert!(
            settles(|| conv.snapshot(sid).is_some_and(|(_, items)| items
                .iter()
                .any(|i| format!("{i:?}").contains("ack-nudge"))))
            .await,
            "the driver never processed the nudge + the liveness frames after it"
        );

        let blocked = store.get(sid).expect("session state");
        assert_eq!(
            blocked.mode,
            SessionMode::Approval,
            "the session must still report that it is blocked on the user — reporting \
             `responding` here is the lying-state half of the wedge"
        );
        assert!(
            blocked.pending().is_some(),
            "the approval card must survive the nudge — it lives only inside this driver, \
             so once it is gone nothing can answer the CLI and the worker wedges silently"
        );

        // The card is still real: answering it unblocks the CLI for good.
        assert!(
            store.submit_managed_decision(sid, true),
            "the parked approval should still be answerable"
        );
        assert!(
            settles(|| store.get(sid).is_some_and(|s| s.mode == SessionMode::Input)).await,
            "the CLI should have finished its turn once the approval was answered, got {:?}",
            store.get(sid).map(|s| s.mode)
        );
        assert!(
            store.get(sid).is_some_and(|s| s.pending().is_none()),
            "a finished turn leaves no phantom card"
        );

        store.terminate_managed(sid);
    }

    /// "Always allow" and an MCP form elicitation through the real driver
    /// loop: the stub records the two `control_response`s it receives.
    #[cfg(unix)]
    #[tokio::test]
    async fn always_and_an_elicitation_answer_reach_the_cli_end_to_end() {
        use std::os::unix::fs::PermissionsExt;
        let dir = ScratchDir(
            std::env::temp_dir().join(format!("claudemon-e2e-{}", uuid::Uuid::new_v4())),
        );
        std::fs::create_dir_all(&dir.0).expect("scratch dir");
        let log = dir.0.join("responses.log");
        let bin = dir.0.join("stub-claude-always");
        let script = r#"#!/bin/sh
LOG='__LOG__'
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      printf '%s\n' '{"type":"control_request","request_id":"cli-1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"npm test"},"tool_use_id":"tu-1","permission_suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"npm test:*"}],"behavior":"allow","destination":"localSettings"}]}}'
      ;;
    *'"request_id":"cli-1"'*)
      printf '%s\n' "$line" >> "$LOG"
      printf '%s\n' '{"type":"control_request","request_id":"cli-2","request":{"subtype":"elicitation","mcp_server_name":"jira","message":"Key?","mode":"form","requested_schema":{"type":"object","properties":{"key":{"type":"string"}},"required":["key"]}}}'
      ;;
    *'"request_id":"cli-2"'*)
      printf '%s\n' "$line" >> "$LOG"
      printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"done","duration_ms":1,"usage":{"input_tokens":1,"output_tokens":1},"total_cost_usd":0.01}'
      ;;
  esac
done
"#
        .replace("__LOG__", &log.to_string_lossy());
        std::fs::write(&bin, script).expect("writing the stub CLI");
        let mut perms = std::fs::metadata(&bin)
            .expect("stub metadata")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&bin, perms).expect("chmod the stub CLI");

        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let sid = "e2e-always";
        store.register_managed(sid, &dir.0.to_string_lossy(), "claude");
        store.set_transport(sid, crate::session::state::Transport::Stream);
        spawn_session(
            store.clone(),
            conv.clone(),
            SpawnConfig {
                session_id: sid.to_string(),
                cwd: dir.0.to_string_lossy().to_string(),
                bin: bin.to_string_lossy().to_string(),
                model: None,
                effort: None,
                permission_mode: None,
                resume: None,
                fork_session: false,
                resume_at: None,
                extra_args: vec![],
                env: HashMap::new(),
                yolo: false,
                facade: Facade::default(),
            },
        );
        assert!(settles(|| store.is_managed(sid)).await);
        assert!(matches!(
            store.submit_message(sid, "run the tests".into()),
            crate::session::MessageOutcome::Sent
        ));
        assert!(
            settles(|| store
                .get(sid)
                .is_some_and(|s| s.mode == SessionMode::Approval))
            .await
        );
        let card = store.get(sid).and_then(|s| s.pending().cloned());
        let Some(Pending::Approval { raw, .. }) = card else {
            panic!("expected an approval card, got {card:?}");
        };
        assert_eq!(
            raw["always_options"][0]["label"],
            "Always allow Bash(npm test:*) this session"
        );
        // What `POST /approve {decision:"yes", alwaysOption}` sends.
        let option = raw["always_options"][0]["id"].as_str().unwrap().to_owned();
        assert_eq!(option, "cli-1:0");
        assert!(store.submit_managed_decision(
            sid,
            crate::session::ManagedDecision {
                approve: true,
                always_option: Some(option),
                request_id: Some("cli-1".into()),
                ..Default::default()
            }
        ));
        assert!(
            settles(|| store
                .get(sid)
                .is_some_and(|s| s.mode == SessionMode::Question))
            .await
        );
        assert!(store.submit_managed_answer(
            sid,
            ManagedAnswer {
                answers: Some(vec!["ABC-1".into(), "Submit".into()]),
                ..Default::default()
            }
        ));
        assert!(
            settles(|| std::fs::read_to_string(&log).is_ok_and(|l| l.lines().count() >= 2)).await,
            "the stub never received both answers"
        );
        let lines: Vec<Value> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            lines[0]["response"]["response"],
            json!({
                "behavior": "allow",
                "updatedInput": { "command": "npm test" },
                "updatedPermissions": [ { "type": "addRules",
                    "rules": [ { "toolName": "Bash", "ruleContent": "npm test:*" } ],
                    "behavior": "allow", "destination": "session" } ],
                "decisionClassification": "user_permanent"
            })
        );
        assert_eq!(
            lines[1]["response"]["response"],
            json!({ "action": "accept", "content": { "key": "ABC-1" } })
        );
        store.terminate_managed(sid);
    }

    /// A stand-in `claude` that launches a REAL background shell the way the
    /// CLI does (a direct child whose stdout is `<cwd>/<sid>/tasks/t1.output`),
    /// reports it with the frame shapes captured from CLI 2.1.286, and answers
    /// a `stop_task` control request by killing it and emitting the same
    /// `task_updated {killed}` + `task_notification {stopped}` + success the
    /// real CLI sent.
    #[cfg(unix)]
    fn write_task_stub(dir: &std::path::Path, sid: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("stub-claude-tasks");
        let script = r#"#!/bin/sh
SID=__SID__
out="$PWD/$SID/tasks/t1.output"
mkdir -p "$PWD/$SID/tasks"
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      (echo started; exec sleep 30) > "$out" 2>&1 &
      bg=$!
      printf '%s\n' "{\"type\":\"system\",\"subtype\":\"background_tasks_changed\",\"tasks\":[{\"task_id\":\"t1\",\"task_type\":\"local_bash\",\"description\":\"sleep 30\"}],\"session_id\":\"$SID\"}"
      printf '%s\n' "{\"type\":\"system\",\"subtype\":\"task_started\",\"task_id\":\"t1\",\"tool_use_id\":\"tu-bg\",\"description\":\"sleep 30\",\"is_backgrounded\":true,\"task_type\":\"local_bash\",\"session_id\":\"$SID\"}"
      printf '%s\n' "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"tool_use_id\":\"tu-bg\",\"type\":\"tool_result\",\"content\":\"Command running in background with ID: t1. Output is being written to: $out. You will be notified when it completes.\",\"is_error\":false}]},\"parent_tool_use_id\":null,\"session_id\":\"$SID\",\"tool_use_result\":{\"backgroundTaskId\":\"t1\"}}"
      printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"ok","duration_ms":1,"usage":{"input_tokens":1,"output_tokens":1},"total_cost_usd":0.01}'
      ;;
    *'"subtype":"stop_task"'*)
      rid=$(printf '%s' "$line" | sed 's/.*"request_id":"\([^"]*\)".*/\1/')
      kill "$bg" 2>/dev/null
      # The CLI stamps the real end time; a fixed one ages out of retention.
      ended="$(date +%s)000"
      printf '%s\n' "{\"type\":\"system\",\"subtype\":\"background_tasks_changed\",\"tasks\":[],\"session_id\":\"$SID\"}"
      printf '%s\n' "{\"type\":\"system\",\"subtype\":\"task_updated\",\"task_id\":\"t1\",\"patch\":{\"status\":\"killed\",\"end_time\":$ended},\"session_id\":\"$SID\"}"
      printf '%s\n' "{\"type\":\"system\",\"subtype\":\"task_notification\",\"task_id\":\"t1\",\"tool_use_id\":\"tu-bg\",\"status\":\"stopped\",\"output_file\":\"$out\",\"summary\":\"sleep 30\",\"session_id\":\"$SID\"}"
      printf '%s\n' "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"$rid\",\"response\":{}}}"
      ;;
  esac
done
kill "$bg" 2>/dev/null
"#
        .replace("__SID__", sid);
        std::fs::write(&path, script).expect("writing the stub CLI");
        let mut perms = std::fs::metadata(&path)
            .expect("stub metadata")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).expect("chmod the stub CLI");
        path
    }

    /// A stub `claude` speaking the history-control shapes observed live on
    /// CLI 2.1.299: user frames are replayed (`isReplay`) with their uuid, a
    /// turn streams thinking then text, `/compact` brackets a
    /// `compact_boundary`, and `rewind_files` answers a dry run with a result
    /// and a real one with the CLI's no-checkpoint error. It records its argv
    /// and checkpointing env for the test to read.
    #[cfg(unix)]
    fn write_history_stub(dir: &std::path::Path) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("stub-claude-history");
        let script = r#"#!/bin/sh
printf '%s\n' "$*" > "$PWD/argv.txt"
printf '%s\n' "$CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING" > "$PWD/env.txt"
while IFS= read -r line; do
  case "$line" in
    *'"subtype":"rewind_files"'*)
      rid=$(printf '%s' "$line" | sed 's/.*"request_id":"\([^"]*\)".*/\1/')
      case "$line" in
        *'"dry_run":true'*)
          printf '%s\n' "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"$rid\",\"response\":{\"canRewind\":true,\"filesChanged\":[\"a.txt\"],\"insertions\":0,\"deletions\":1}}}" ;;
        *)
          printf '%s\n' "{\"type\":\"control_response\",\"response\":{\"subtype\":\"error\",\"request_id\":\"$rid\",\"error\":\"No file checkpoint found for this message.\"}}" ;;
      esac
      ;;
    *'"type":"control_request"'*) ;;
    *'"text":"/compact'*)
      printf '%s\n' '{"type":"system","subtype":"status","status":"compacting"}'
      printf '%s\n' '{"type":"system","subtype":"status","status":null,"compact_result":"success"}'
      printf '%s\n' '{"type":"system","subtype":"compact_boundary","compact_metadata":{"trigger":"manual","pre_tokens":25000,"post_tokens":2764}}'
      printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"num_turns":0,"usage":{"input_tokens":0,"output_tokens":0},"total_cost_usd":0.01}'
      ;;
    *'"type":"user"'*)
      uuid=$(printf '%s' "$line" | sed 's/.*"uuid":"\([^"]*\)".*/\1/')
      printf '%s\n' "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"hi\"}]},\"parent_tool_use_id\":null,\"uuid\":\"$uuid\",\"isReplay\":true}"
      printf '%s\n' '{"type":"stream_event","event":{"type":"message_start","message":{"id":"msg_1","model":"claude-haiku-5-5"}}}'
      printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Let me think."}}}'
      printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Hello"}}}'
      printf '%s\n' '{"type":"assistant","message":{"id":"msg_1","model":"claude-haiku-5-5","content":[{"type":"thinking","thinking":"Let me think.","signature":"s"}]}}'
      printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"Hello","usage":{"input_tokens":1,"output_tokens":1},"total_cost_usd":0.01}'
      ;;
  esac
done
"#;
        std::fs::write(&path, script).expect("writing the stub CLI");
        let mut perms = std::fs::metadata(&path)
            .expect("stub metadata")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).expect("chmod the stub CLI");
        path
    }

    /// A message sent while a turn runs (a steer) is echoed WITHOUT a uuid:
    /// the CLI files it under its own, so nothing can rewind or fork at it.
    /// A message that starts a turn keeps the uuid it was sent with.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_steered_message_carries_no_uuid() {
        use std::os::unix::fs::PermissionsExt;
        let dir = ScratchDir(
            std::env::temp_dir().join(format!("claudemon-steer-{}", uuid::Uuid::new_v4())),
        );
        std::fs::create_dir_all(&dir.0).expect("scratch dir");
        // The first prompt opens a turn that only the second one closes.
        let bin = dir.0.join("stub-claude-steer");
        std::fs::write(
            &bin,
            r#"#!/bin/sh
n=0
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      n=$((n+1))
      if [ "$n" = 1 ]; then
        printf '%s\n' '{"type":"stream_event","event":{"type":"message_start","message":{"id":"m1","model":"claude-haiku-5-5"}}}'
      else
        printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"usage":{"input_tokens":1,"output_tokens":1},"total_cost_usd":0}'
      fi
      ;;
  esac
done
"#,
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let sid = "e2e-steer";
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed(sid, &dir.0.to_string_lossy(), "claude");
        store.set_transport(sid, crate::session::state::Transport::Stream);
        spawn_session(
            store.clone(),
            conv.clone(),
            SpawnConfig {
                session_id: sid.to_string(),
                cwd: dir.0.to_string_lossy().to_string(),
                bin: bin.to_string_lossy().to_string(),
                model: None,
                effort: None,
                permission_mode: None,
                resume: None,
                fork_session: false,
                resume_at: None,
                extra_args: vec![],
                env: HashMap::new(),
                yolo: false,
                facade: Facade::default(),
            },
        );
        assert!(settles(|| store.is_managed(sid)).await);
        let users = || {
            conv.snapshot(sid)
                .map(|(_, items)| items)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|i| match i {
                    ConversationItem::UserMessage { text, uuid, .. } => Some((text, uuid)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        store.submit_message(sid, "first".into());
        assert!(
            settles(|| store
                .get(sid)
                .is_some_and(|s| s.mode == SessionMode::Responding)
                && users().len() == 1)
            .await
        );
        store.submit_message(sid, "steered".into());
        assert!(settles(|| store.get(sid).is_some_and(|s| s.mode == SessionMode::Input)).await);
        let users = users();
        assert_eq!(users.len(), 2, "{users:?}");
        assert!(
            users[0].1.is_some(),
            "a turn-starting message keeps its uuid"
        );
        assert_eq!(users[1], ("steered".to_string(), None));
        store.terminate_managed(sid);
    }

    /// History controls end to end through the real driver: the user echo
    /// carries the uuid its frame was sent with (and the CLI's replay of it
    /// renders nothing twice), thinking lands once as reasoning, `/compact`
    /// marks the boundary and counts it, and `rewind_files` answers with the
    /// CLI's own verdict.
    #[cfg(unix)]
    #[tokio::test]
    async fn history_controls_round_trip_through_the_driver() {
        let dir = ScratchDir(
            std::env::temp_dir().join(format!("claudemon-history-{}", uuid::Uuid::new_v4())),
        );
        std::fs::create_dir_all(&dir.0).expect("scratch dir");
        let sid = "e2e-history";
        let bin = write_history_stub(&dir.0);
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed(sid, &dir.0.to_string_lossy(), "claude");
        store.set_transport(sid, crate::session::state::Transport::Stream);
        spawn_session(
            store.clone(),
            conv.clone(),
            SpawnConfig {
                session_id: sid.to_string(),
                cwd: dir.0.to_string_lossy().to_string(),
                bin: bin.to_string_lossy().to_string(),
                model: None,
                effort: None,
                permission_mode: None,
                resume: None,
                fork_session: false,
                resume_at: None,
                extra_args: vec![],
                env: HashMap::new(),
                yolo: false,
                facade: Facade::default(),
            },
        );
        assert!(settles(|| store.is_managed(sid)).await);
        assert!(matches!(
            store.submit_message(sid, "hi".into()),
            crate::session::MessageOutcome::Sent
        ));
        let items = || {
            conv.snapshot(sid)
                .map(|(_, items)| items)
                .unwrap_or_default()
        };
        assert!(
            settles(
                || store.get(sid).is_some_and(|s| s.mode == SessionMode::Input)
                    && items()
                        .iter()
                        .any(|i| matches!(i, ConversationItem::AssistantText { .. }))
            )
            .await
        );
        let argv = std::fs::read_to_string(dir.0.join("argv.txt")).unwrap();
        assert!(argv.contains("--replay-user-messages"), "{argv}");
        assert_eq!(
            std::fs::read_to_string(dir.0.join("env.txt"))
                .unwrap()
                .trim(),
            "true"
        );
        let snapshot = items();
        let users: Vec<_> = snapshot
            .iter()
            .filter_map(|i| match i {
                ConversationItem::UserMessage { uuid, .. } => Some(uuid.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(users.len(), 1, "the replayed frame is not a second message");
        let uuid = users[0].clone().expect("the echo carries the sent uuid");
        let reasoning: Vec<_> = snapshot
            .iter()
            .filter_map(|i| match i {
                ConversationItem::Reasoning { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(reasoning, vec!["Let me think."]);
        assert!(snapshot
            .iter()
            .any(|i| matches!(i, ConversationItem::AssistantText { text, .. } if text == "Hello")));

        let control = store.managed_session_control(sid).expect("history control");
        let ask = |action| {
            let control = control.clone();
            async move {
                let (reply, verdict) = tokio::sync::oneshot::channel();
                control
                    .send(ManagedSessionControl { action, reply })
                    .unwrap();
                tokio::time::timeout(std::time::Duration::from_secs(5), verdict)
                    .await
                    .expect("answered")
                    .expect("driver replied")
            }
        };
        assert_eq!(
            ask(SessionControlAction::Compact { instructions: None }).await,
            Ok(json!({ "queued": true }))
        );
        assert!(
            settles(|| store
                .get(sid)
                .is_some_and(|s| s.compaction_count == 1 && !s.compacting))
            .await
        );
        assert!(store.get(sid).unwrap().last_compact_at.is_some());
        let snapshot = items();
        assert!(snapshot.iter().any(|i| matches!(i,
            ConversationItem::SlashCommand { name, .. } if name == "compact")));
        assert!(snapshot.iter().any(|i| matches!(i,
            ConversationItem::Compaction { trigger: Some(t), pre_tokens: Some(25000), post_tokens: Some(2764), .. }
                if t == "manual")));

        let preview = ask(SessionControlAction::RewindFiles {
            user_message_id: uuid.clone(),
            dry_run: true,
        })
        .await
        .expect("a dry run succeeds");
        assert_eq!(preview["canRewind"], true);
        assert_eq!(preview["filesChanged"], json!(["a.txt"]));
        assert_eq!(
            ask(SessionControlAction::RewindFiles {
                user_message_id: uuid,
                dry_run: false,
            })
            .await,
            Err("No file checkpoint found for this message.".to_string())
        );
        let refused = ask(SessionControlAction::Revert {
            user_message_id: Some("x".into()),
            before_turn_id: None,
        })
        .await
        .unwrap_err();
        assert!(refused.contains("rewindFiles"), "{refused}");

        store.terminate_managed(sid);
    }

    /// A resumed stream session opens with its prior history (its driver only
    /// narrates new turns), seeded once from the transcript — never on top of a
    /// log that already exists.
    #[tokio::test]
    async fn resume_seeds_prior_history_once_from_the_transcript() {
        use crate::session::conversation::tests::{transcript_fixture, two_turn_rows};
        let (_dir, path) = transcript_fixture(&two_turn_rows());
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.hydrate(vec![crate::store::RestoredSession {
            id: "resumed".into(),
            cwd: Some("/work".into()),
            tool_calls: 0,
            created_at: 1000,
            last_event_at: 2000,
            user_prompt_count: 1,
            model: None,
            requested_model: None,
            requested_selection: None,
            transcript_path: Some(path),
            config_root: None,
            provider: None,
            transport: None,
        }]);
        seed_resumed_history(&store, &conv, "resumed").await;
        let (seq, items) = conv.snapshot("resumed").expect("history seeded");
        let text = serde_json::to_string(&items).unwrap();
        assert!(text.contains("pick this up later"));
        assert!(text.contains("Noted where we left off."));
        seed_resumed_history(&store, &conv, "resumed").await;
        assert_eq!(
            conv.snapshot("resumed").unwrap().0,
            seq,
            "never seeded twice"
        );
        // Unknown sessions and missing transcripts are a quiet no-op.
        seed_resumed_history(&store, &conv, "never-seen").await;
        assert!(!conv.has_conversation("never-seen"));
    }

    /// Idle shutdown end to end through the real driver: the quiet session's
    /// CLI is wound down, the row ends Stopped with `stop_reason: "idle"`
    /// (Paused, resumable), and a process the CLI started — an MCP server, a
    /// background shell — dies with it instead of being orphaned.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn idle_shutdown_stops_the_cli_and_everything_it_started() {
        use std::os::unix::fs::PermissionsExt;
        let dir = ScratchDir(
            std::env::temp_dir().join(format!("claudemon-idle-{}", uuid::Uuid::new_v4())),
        );
        std::fs::create_dir_all(&dir.0).expect("scratch dir");
        let pidfile = dir.0.join("server.pid");
        let bin = dir.0.join("stub-claude-idle");
        // Starts a long-lived child (a stand-in MCP server), then reads stdin
        // until EOF like the real CLI.
        let script = format!(
            "#!/bin/sh\nsleep 600 </dev/null >/dev/null 2>&1 &\necho $! > '{}'\nwhile IFS= read -r line; do :; done\n",
            pidfile.display()
        );
        std::fs::write(&bin, script).expect("writing the stub CLI");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let sid = "idle-e2e";
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed(sid, &dir.0.to_string_lossy(), "claude");
        store.set_transport(sid, crate::session::state::Transport::Stream);
        spawn_session(
            store.clone(),
            conv.clone(),
            SpawnConfig {
                session_id: sid.to_string(),
                cwd: dir.0.to_string_lossy().to_string(),
                bin: bin.to_string_lossy().to_string(),
                model: None,
                effort: None,
                permission_mode: None,
                resume: None,
                fork_session: false,
                resume_at: None,
                extra_args: vec![],
                env: HashMap::new(),
                yolo: false,
                facade: Facade::default(),
            },
        );
        assert!(settles(|| store.is_managed(sid) && pidfile.exists()).await);
        let server: i32 = settles_value(|| {
            std::fs::read_to_string(&pidfile)
                .ok()
                .and_then(|pid| pid.trim().parse().ok())
        })
        .await
        .expect("the stub's server pid");
        let alive = |pid: i32| {
            std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
                stat.rsplit_once(')')
                    .and_then(|(_, rest)| rest.trim_start().chars().next())
                    .is_some_and(|state| state != 'Z' && state != 'X')
            })
        };
        assert!(alive(server));

        assert_eq!(
            store.stop_idle_sessions(std::time::Duration::ZERO),
            vec![sid.to_string()]
        );
        assert!(
            settles(|| store
                .get(sid)
                .is_some_and(|s| s.mode == SessionMode::Stopped))
            .await,
            "the driver winds down and publishes the end"
        );
        assert_eq!(store.get(sid).unwrap().stop_reason.as_deref(), Some("idle"));
        assert!(
            settles(|| !alive(server)).await,
            "the CLI's child must not outlive the session"
        );
    }

    async fn settles_value<T>(mut value: impl FnMut() -> Option<T>) -> Option<T> {
        for _ in 0..600 {
            if let Some(value) = value() {
                return Some(value);
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        value()
    }

    /// Background tasks end to end through the real driver: the list fills
    /// from the frames, the shell's pid is PROVEN (Linux), the log is the
    /// task's own file, `stop_task` round-trips through the control protocol,
    /// and none of it moves the mode — an ambient shell never holds busy.
    #[cfg(unix)]
    #[tokio::test]
    async fn background_task_list_pid_and_stop_task_round_trip() {
        let dir = ScratchDir(
            std::env::temp_dir().join(format!("claudemon-tasks-{}", uuid::Uuid::new_v4())),
        );
        std::fs::create_dir_all(&dir.0).expect("scratch dir");
        let sid = "e2e-tasks";
        let bin = write_task_stub(&dir.0, sid);
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed(sid, &dir.0.to_string_lossy(), "claude");
        store.set_transport(sid, crate::session::state::Transport::Stream);
        spawn_session(
            store.clone(),
            conv.clone(),
            SpawnConfig {
                session_id: sid.to_string(),
                cwd: dir.0.to_string_lossy().to_string(),
                bin: bin.to_string_lossy().to_string(),
                model: None,
                effort: None,
                permission_mode: None,
                resume: None,
                fork_session: false,
                resume_at: None,
                extra_args: vec![],
                env: HashMap::new(),
                yolo: false,
                facade: Facade::default(),
            },
        );
        assert!(settles(|| store.is_managed(sid)).await);
        assert!(matches!(
            store.submit_message(sid, "start a server".into()),
            crate::session::MessageOutcome::Sent
        ));
        let task = |s: &SessionStore| {
            s.get(sid).and_then(|st| {
                st.background_task_list
                    .iter()
                    .find(|t| t.id == "t1")
                    .cloned()
            })
        };
        assert!(
            settles(|| task(&store).is_some_and(|t| t.has_output)).await,
            "the launch result should name the task's output file: {:?}",
            task(&store)
        );
        assert!(
            settles(|| store.get(sid).is_some_and(|s| s.mode == SessionMode::Input)).await,
            "an ambient background shell must not hold the session busy"
        );
        let running = task(&store).unwrap();
        assert!(running.is_running());
        assert_eq!(running.description.as_deref(), Some("sleep 30"));
        let expected = dir.0.join(sid).join("tasks").join("t1.output");
        assert_eq!(running.output_file.as_deref(), Some(expected.as_path()));
        #[cfg(target_os = "linux")]
        {
            let pid = running.pid.expect("the shell's pid is provable on Linux");
            let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            assert!(
                String::from_utf8_lossy(&cmd).contains("sleep"),
                "the proven pid must be the task's own process"
            );
        }
        let read = crate::session::background_tasks::read_output(&expected, Some(0), 1024)
            .expect("the log is readable");
        assert_eq!(read.text, "started\n");

        // Stop through the CLI's own control request.
        let control = store
            .managed_task_control(sid)
            .expect("stream task control");
        let (reply, verdict) = tokio::sync::oneshot::channel();
        control
            .stop
            .send(ManagedTaskStop {
                task_id: "t1".into(),
                reply,
            })
            .unwrap();
        let verdict = tokio::time::timeout(std::time::Duration::from_secs(5), verdict)
            .await
            .expect("stop_task answered")
            .expect("driver replied");
        assert_eq!(verdict, Ok(()));
        let stopped = task(&store).unwrap();
        assert_eq!(stopped.status, "stopped");
        assert!(stopped.ended_at.is_some());
        assert_eq!(store.get(sid).unwrap().mode, SessionMode::Input);

        // A task that is no longer running is refused without asking the CLI.
        let (reply, verdict) = tokio::sync::oneshot::channel();
        control
            .stop
            .send(ManagedTaskStop {
                task_id: "t1".into(),
                reply,
            })
            .unwrap();
        assert!(verdict.await.unwrap().is_err());

        store.terminate_managed(sid);
    }

    #[tokio::test]
    async fn resume_continues_the_prior_task_list() {
        use crate::session::conversation::tests::transcript_fixture;
        let rows = vec![
            json!({"type":"assistant","message":{"role":"assistant","content":[
                {"type":"tool_use","id":"tc1","name":"TaskCreate",
                 "input":{"subject":"Old task","description":"d","activeForm":"Doing old"}}]}}),
            json!({"type":"user","message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"tc1","content":"Task #1 created successfully: Old task"}]},
                "toolUseResult":{"task":{"id":"1","subject":"Old task"}}}),
            json!({"type":"assistant","message":{"role":"assistant","content":[
                {"type":"tool_use","id":"tu1","name":"TaskUpdate",
                 "input":{"taskId":"1","status":"in_progress"}}]}}),
        ];
        let (_dir, path) = transcript_fixture(&rows);
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.hydrate(vec![crate::store::RestoredSession {
            id: "resumed-tasks".into(),
            cwd: Some("/work".into()),
            tool_calls: 0,
            created_at: 1000,
            last_event_at: 2000,
            user_prompt_count: 1,
            model: None,
            requested_model: None,
            requested_selection: None,
            transcript_path: Some(path),
            config_root: None,
            provider: None,
            transport: None,
        }]);
        let tasks = seed_resumed_history(&store, &conv, "resumed-tasks").await;
        let plan = store
            .get("resumed-tasks")
            .unwrap()
            .plan
            .expect("plan restored");
        assert_eq!(plan.steps.len(), 1);
        assert_eq!(plan.steps[0].status, PlanStatus::InProgress);

        // The live fold continues it: an update to the OLD id lands, and a new
        // create joins the list instead of replacing it.
        let mut totals = StreamTotals {
            tasks,
            ..StreamTotals::default()
        };
        let updates = translate(&task_update("1", "completed"), &mut totals);
        assert_eq!(plans(&updates)[0].steps[0].status, PlanStatus::Completed);
        translate(&task_create("tc2", "New task"), &mut totals);
        let updates = translate(&task_created("tc2", json!("2")), &mut totals);
        let plan = plans(&updates);
        assert_eq!(plan[0].steps.len(), 2);
        assert_eq!(plan[0].steps[0].content, "Old task");
        assert_eq!(plan[0].steps[1].content, "New task");
    }

    #[test]
    fn the_turn_our_fallback_interrupt_aborted_does_not_flash_idle() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let sid = "sid-fallback";
        store.register_managed(sid, "/w", "claude");
        let (out_tx, _out_rx) = mpsc::unbounded_channel::<Value>();
        let mut cur_mode = SessionMode::Responding;
        let mut acc = UsageAcc::default();
        let mut totals = StreamTotals::default();
        totals.protocol.fallback_interrupt_owed = true;
        let yolo = AtomicBool::new(false);
        let mut pa: VecDeque<ParkedCanUse> = VecDeque::new();
        let mut pc: HashMap<String, PendingControl> = HashMap::new();
        let (mut bg, mut sup) = (false, false);
        let aborted = json!({ "type": "result", "subtype": "error_during_execution",
            "is_error": true, "terminal_reason": "aborted_streaming" });
        handle_line(
            &aborted,
            &store,
            &conv,
            sid,
            &out_tx,
            &mut cur_mode,
            &mut acc,
            &mut totals,
            &yolo,
            &mut pa,
            &mut pc,
            &mut bg,
            &mut sup,
        );
        assert_eq!(
            cur_mode,
            SessionMode::Responding,
            "our message's turn follows"
        );
        assert!(!totals.protocol.fallback_interrupt_owed);
        // That turn's own result idles as usual.
        let done = json!({ "type": "result", "subtype": "success", "is_error": false });
        handle_line(
            &done,
            &store,
            &conv,
            sid,
            &out_tx,
            &mut cur_mode,
            &mut acc,
            &mut totals,
            &yolo,
            &mut pa,
            &mut pc,
            &mut bg,
            &mut sup,
        );
        assert_eq!(cur_mode, SessionMode::Input);
    }

    /// A stand-in `claude` that appends every stdin line to `log` and answers
    /// control requests: an `apply_flag_settings` naming `bogus` is refused,
    /// one naming `silent` gets no answer at all, everything else succeeds.
    /// It never emits `system/init`.
    #[cfg(unix)]
    fn write_logging_stub(dir: &std::path::Path, log: &std::path::Path) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("stub-claude-log");
        let script = format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s\n' "$line" >> '{log}'
  case "$line" in
    *'"type":"control_request"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
      case "$line" in
        *bogus*) printf '%s\n' "{{\"type\":\"control_response\",\"response\":{{\"subtype\":\"error\",\"request_id\":\"$id\",\"error\":\"invalid effort level\"}}}}" ;;
        *silent*) ;;
        *) printf '%s\n' "{{\"type\":\"control_response\",\"response\":{{\"subtype\":\"success\",\"request_id\":\"$id\",\"response\":{{}}}}}}" ;;
      esac
      ;;
  esac
done
"#,
            log = log.display()
        );
        std::fs::write(&path, script).expect("writing the stub CLI");
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[cfg(unix)]
    fn spawn_logging(
        tag: &str,
    ) -> (
        ScratchDir,
        SessionStore,
        ConversationStore,
        std::path::PathBuf,
    ) {
        let dir = ScratchDir(
            std::env::temp_dir().join(format!("claudemon-{tag}-{}", uuid::Uuid::new_v4())),
        );
        std::fs::create_dir_all(&dir.0).expect("scratch dir");
        let log = dir.0.join("stdin.jsonl");
        let bin = write_logging_stub(&dir.0, &log);
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed(tag, &dir.0.to_string_lossy(), "claude");
        store.set_transport(tag, crate::session::state::Transport::Stream);
        spawn_session(
            store.clone(),
            conv.clone(),
            SpawnConfig {
                session_id: tag.to_string(),
                cwd: dir.0.to_string_lossy().to_string(),
                bin: bin.to_string_lossy().to_string(),
                model: None,
                effort: None,
                permission_mode: None,
                resume: None,
                fork_session: false,
                resume_at: None,
                extra_args: vec![],
                env: HashMap::new(),
                yolo: false,
                facade: Facade::default(),
            },
        );
        (dir, store, conv, log)
    }

    #[cfg(unix)]
    fn logged(log: &std::path::Path) -> Vec<Value> {
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    /// Before the CLI's first `system/init`, a `now` must not become an
    /// interrupt: one landing before the first turn starts aborts that turn
    /// and neither message is answered.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_now_before_init_is_sent_plain_and_never_interrupts() {
        let (_dir, store, _conv, log) = spawn_logging("pre-init-now");
        let sid = "pre-init-now";
        assert!(settles(|| store.is_managed(sid)).await);
        assert!(matches!(
            store.submit_message(sid, "first".into()),
            crate::session::MessageOutcome::Sent
        ));
        // The session reads as busy now (the first message is in flight)…
        assert!(matches!(
            store.submit_message_with(sid, "actually, stop".into(), Delivery::Now),
            crate::session::MessageOutcome::Sent
        ));
        assert!(
            settles(|| logged(&log).iter().filter(|v| v["type"] == "user").count() == 2).await,
            "both messages reach the CLI"
        );
        let frames = logged(&log);
        assert!(
            !frames
                .iter()
                .any(|v| v["request"]["subtype"] == "interrupt"),
            "no interrupt may be written before init: {frames:?}"
        );
        for user in frames.iter().filter(|v| v["type"] == "user") {
            assert!(user["uuid"].is_string());
            assert!(user.get("priority").is_none() && user.get("origin").is_none());
        }
        store.terminate_managed(sid);
    }

    /// Attached uploads reach the CLI's stdin as base64 image blocks ahead
    /// of the text, in the one user frame.
    #[cfg(unix)]
    #[tokio::test]
    async fn attached_images_reach_the_cli_as_image_blocks_before_the_text() {
        use crate::session::images::{self, tests as fixture, ImageUse};
        let (_dir, store, _conv, log) = spawn_logging("image-blocks");
        let sid = "image-blocks";
        assert!(settles(|| store.is_managed(sid)).await);
        assert_eq!(store.image_use(sid), ImageUse::Inline);
        let uploads = fixture::dir();
        let upload = fixture::put(&uploads, "m-1-abcdef01.png", &fixture::png(3, 4));
        let prepared = images::prepare_in(&[upload], ImageUse::Inline, &uploads).unwrap();
        assert!(matches!(
            store.submit_message_images(
                sid,
                "what is this?".into(),
                Delivery::Steer,
                crate::session::MessageSender::Human,
                prepared.clone(),
            ),
            crate::session::MessageOutcome::Sent
        ));
        assert!(settles(|| logged(&log).iter().any(|v| v["type"] == "user")).await);
        let frames = logged(&log);
        let user = frames.iter().find(|v| v["type"] == "user").unwrap();
        assert_eq!(
            user["message"]["content"],
            json!([
                { "type": "image", "source": { "type": "base64",
                    "media_type": "image/png", "data": prepared[0].data } },
                { "type": "text", "text": "what is this?" }
            ])
        );
        store.terminate_managed(sid);
    }

    /// `/model`'s confirming path: the answer is the CLI's own verdict, and a
    /// refusal never becomes a "⚠️ Error:" item in the conversation.
    #[cfg(unix)]
    #[tokio::test]
    async fn live_switches_wait_for_the_clis_verdict() {
        use crate::session::ModelSwitch;
        let (_dir, store, conv, log) = spawn_logging("confirmed-switch");
        let sid = "confirmed-switch";
        assert!(settles(|| store.is_managed(sid)).await);
        let switch = |model: Option<&str>, effort: Option<&str>| ModelSwitch {
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
        };
        let wait = std::time::Duration::from_secs(5);
        assert_eq!(
            store
                .set_managed_model_confirmed(sid, switch(None, Some("low")), wait)
                .await,
            Some(Ok(()))
        );
        assert_eq!(
            store
                .set_managed_model_confirmed(sid, switch(Some("opus"), Some("high")), wait)
                .await,
            Some(Ok(()))
        );
        let refused = store
            .set_managed_model_confirmed(sid, switch(Some("opus"), Some("bogus")), wait)
            .await
            .expect("a confirming driver")
            .expect_err("the CLI refused the effort");
        assert!(refused.contains("bogus") && refused.contains("invalid effort level"));
        let unanswered = store
            .set_managed_model_confirmed(
                sid,
                switch(None, Some("silent")),
                std::time::Duration::from_millis(300),
            )
            .await
            .unwrap()
            .expect_err("no answer is not a success");
        assert!(unanswered.contains("did not confirm"));
        let sent = logged(&log);
        assert!(sent.iter().any(|v| v["request"]
            == json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": "low" } })));
        let items = serde_json::to_string(&conv.snapshot(sid).map(|s| s.1)).unwrap();
        assert!(!items.contains("Error"), "{items}");
        // A session with no confirming driver falls back to the plain path.
        assert_eq!(
            store
                .set_managed_model_confirmed("nobody", switch(None, Some("low")), wait)
                .await,
            None
        );
        store.terminate_managed(sid);
    }
}
