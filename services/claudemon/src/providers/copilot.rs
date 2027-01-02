//! GitHub Copilot CLI adapter — drive `copilot -p … --output-format json` and
//! translate its JSONL event stream into claudemon's session model.
//!
//! # Shape: one-shot `-p` per turn, not a long-lived server
//!
//! Copilot CLI has two machine interfaces: the non-interactive `-p/--prompt`
//! mode (one process per turn, JSONL on stdout) and `--acp` (a long-lived
//! Agent Client Protocol server on stdio). This adapter drives the FIRST.
//!
//! That is only viable because of one flag: `--session-id <uuid>` **both
//! creates a session with that id and resumes an existing one** (verified live
//! 2026-08-28 — turn 1 pinned a fresh uuid, turn 2 with the same uuid recalled
//! a codeword from turn 1). So a conversation survives across N separate
//! processes with no sidecar file, no thread registry, and no rejoin dance —
//! the thing `codex.rs` needed the whole `~/.workspacer/codex-threads` sidecar
//! to approximate. It also makes `restartPreservesConversation: true` an honest
//! claim for the first time on a managed provider other than Claude, and makes
//! `--model` / `--effort` genuinely live: the next turn is a new process, so a
//! switch simply changes the argv it is spawned with.
//!
//! What ACP would add, and the evidence that would justify moving:
//!   * mediated tool approvals — `-p` mode CANNOT ask (see below), so a real
//!     "ask to approve" pill is only reachable over ACP;
//!   * one process per session instead of one per turn (~1.5s of CLI startup
//!     per turn is paid on every message today);
//!   * mid-turn model switching rather than next-turn.
//!
//! Against: an ACP handshake probe (2026-08-28) showed `session/new` returns
//! session *modes* and `configOptions` but **no model list and no model config
//! option**, so ACP buys us nothing on the model-picker front; and it is a
//! second protocol to keep alive. Move when a user actually needs interactive
//! approvals on Copilot, or when per-turn startup cost shows up as a
//! complaint — not before.
//!
//! # `-p` mode has no approval gate — verified, and it is not what the help says
//!
//! `copilot --help` says `--allow-all-tools` is "required for non-interactive
//! mode". It is not: a `-p` run with NO allow flags happily ran `bash`. What
//! the allow flags actually change is *path/URL confinement*:
//!
//! | flags | tools run? | write outside cwd? |
//! |---|---|---|
//! | none | yes, automatically | **no** — `{"code":"denied"}` |
//! | `--allow-all-tools` | yes | yes |
//! | `--allow-all` (yolo) | yes | yes, plus URLs |
//!
//! A denied tool comes back as `tool.execution_complete` with
//! `success:false, error:{message:"Permission denied and could not request
//! permission from user", code:"denied"}` — the CLI says outright that it has
//! no channel to ask. So this adapter maps the two workspacer permission modes
//! onto the only two tiers `-p` actually has:
//!   * `ask`  → no allow flags: tools auto-run but stay inside the cwd tree;
//!   * `yolo` → `--allow-all`: nothing is confined.
//!
//! The pill is labelled "Workspace only" / "Full access" for copilot rather
//! than "Ask to approve" (see `providerCaps.ts`), because a pill that promised
//! approvals here would be lying.
//!
//! # The Idle-collapse trap (codex.rs:57-67), reached by a different road
//!
//! Copilot's failure surface is worse than Codex's: a hard refusal can print
//! human prose to **stderr while the process exits 0** (the scout observed
//! exactly that on a policy denial), and stdout still carries clean JSONL with
//! no error event in it. Keying "turn over" on process exit — or reading only
//! stdout — renders a totally failed session as a clean completion.
//!
//! [`turn_outcome`] is the guard, and it is pure and unit-tested. A turn is a
//! success only when ALL of: the terminal `result` event
//! arrived, its `exitCode` is 0, the process exit status is 0, and the turn
//! produced *something* (assistant text or a tool call). Anything else emits
//! `AgentUpdate::Error` **before** the `Idle` that returns the session to
//! Input. `translate` never emits `Idle` at all — `assistant.idle` is a
//! liveness event inside the run, not the verdict on it.
//!
//! # Cost
//!
//! Copilot bills in **AI credits (AIU)**, not dollars: `session.usage_checkpoint`
//! carries `totalNanoAiu` and `model.model_call_success` carries a
//! `copilot_usage.token_details` itemization priced in nano-AIU. There is no
//! dollar figure anywhere on the wire, so — exactly like Codex — cost falls
//! through to `session::pricing::estimate_cost` over the token totals, which is
//! an estimate of the underlying vendor list price, not of what GitHub charges
//! your credit balance. Tokens themselves ARE exact: `model.model_call_success`
//! reports real `prompt_tokens` / `completion_tokens` / `cached_tokens`
//! per model call (per-call, hence [`UsageAcc::additive`]), and
//! `model.turn_started` reports Copilot's own
//! `max_context_window_tokens` for the model — better than the window table.

use crate::agent_shim::{AgentProcess, Dormant, EngineRecord, Found, FoundDormant, Record, Stream};
use crate::background_process::BackgroundCommand;
use crate::child_env::SanitizeChildEnvironment;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::Context;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use directories::BaseDirs;

use super::SpawnExtras;
use super::{apply_updates, note_user_send, says, AgentUpdate, Facade, ModelInfo, UsageAcc};
use crate::session::conversation::{ConversationItem, Step};
use crate::session::state::{
    Plan, PlanStatus, PlanStep, SessionMode, SubagentStatus, SubagentUpdate,
};
use crate::session::{ConversationStore, ModelSwitch, SessionStore};

mod children;
use children::Children;

/// The one `--model` value this adapter can promise works: Copilot's own
/// router. See [`list_models`].
pub const AUTO_MODEL: &str = "auto";

/// Copilot's reasoning-effort ladder (`--effort`, choices printed by
/// `copilot --help` on v1.0.81). A superset of Claude's five.
pub const EFFORT_LEVELS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/// List the models a Copilot session can launch with (cached; see
/// [`super::cached_or_fetch`]).
///
/// **This returns `auto` and nothing else, on purpose.** Copilot CLI exposes no
/// model enumeration, and probing for one is a dead end in three independent
/// directions (all checked live against v1.0.81 on 2026-08-28):
///
///   1. there is no `copilot models` subcommand and the generated shell
///      completions carry no model values for `--model`;
///   2. the ACP handshake (`--acp` → `initialize` + `session/new`) returns
///      session modes and `configOptions` but no model list;
///   3. GitHub's Copilot token/model API (`copilot_internal/v2/token`) answers
///      403 to a `gh` OAuth token, so there is nothing to query.
///
/// And the ids are not merely unknown, they are **account-gated**: on the probe
/// account every explicit `--model <id>` was rejected with `Model "<id>" from
/// --model flag is not available` — including `gpt-5-mini` and
/// `claude-haiku-4.5`, the two ids Copilot's own router had just *chosen* for
/// that same account. The captured `modelInfo` says why:
/// `"model_picker_enabled": false`. A curated table of ids from the GitHub
/// changelog would therefore have shipped a picker where every entry fails.
///
/// So: one entry, `auto`, which is always valid; the spawn dialog still allows
/// free-text entry for accounts whose plan does enable the picker, and an id
/// the CLI rejects fails fast and **loudly** — exit 1 with that message on
/// stderr, which [`turn_outcome`] surfaces as `AgentUpdate::Error`.
///
/// The live part that remains is a liveness gate: `bin --version` must run, so
/// a missing/broken CLI errors instead of returning a plausible-looking list.
pub async fn list_models(bin: &str, cwd: &str) -> anyhow::Result<Vec<ModelInfo>> {
    let (owned_bin, owned_cwd) = (bin.to_owned(), cwd.to_owned());
    super::cached_or_refresh(format!("copilot:{bin}"), async move {
        fetch_models(&owned_bin, &owned_cwd).await
    })
    .await
}

async fn fetch_models(bin: &str, cwd: &str) -> anyhow::Result<Vec<ModelInfo>> {
    // Same 10s ceiling as the other listings. `--version` short-circuits before
    // any auth or network work, so this is a pure "is the launcher real" probe.
    let child = Command::new(bin)
        .arg("--version")
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .scrub_host_authority()
        .no_console_window()
        .spawn()
        .with_context(|| format!("running `{bin} --version`"))?;
    let out = tokio::time::timeout(std::time::Duration::from_secs(10), child.wait_with_output())
        .await
        .context("timed out probing the copilot binary")?
        .with_context(|| format!("running `{bin} --version`"))?;
    if !out.status.success() {
        anyhow::bail!("`{bin} --version` exited with {}", out.status);
    }
    Ok(vec![ModelInfo {
        id: AUTO_MODEL.to_string(),
        label: "Auto (Copilot picks)".to_string(),
        default: true,
        effort_levels: EFFORT_LEVELS.iter().map(|s| (*s).to_string()).collect(),
        default_effort: None,
        default_context_window: None,
        max_context_window: None,
        effective_context_window_percent: None,
    }])
}

// ── Pure translation ────────────────────────────────────────────────────────

/// Translate one Copilot JSONL event into zero or more typed updates. Pure and
/// total: unknown event types and missing fields yield an empty/partial result
/// rather than an error.
///
/// Deliberately does NOT emit [`AgentUpdate::Idle`]. `assistant.idle` fires
/// inside a still-running process and says nothing about whether the turn
/// succeeded; the verdict is [`turn_outcome`]'s, once the process is gone and
/// stderr has been read. That separation is the whole mitigation for the
/// exit-0-with-stderr-prose failure shape.
///
/// Assistant text comes from `assistant.message_delta` (the streaming path),
/// not from the whole-message `assistant.message`, so the two can't
/// double-render. The driver keeps a per-`messageId` tally and emits the
/// remainder from `assistant.message` when no deltas arrived for that id (a
/// `--stream` off / non-streaming model fallback) — see
/// [`message_tail`].
pub fn translate(event: &Value) -> Vec<AgentUpdate> {
    let ty = event.get("type").and_then(Value::as_str).unwrap_or("");
    let data = event.get("data").cloned().unwrap_or(Value::Null);
    let mut out = Vec::new();

    // A SUB-agent's own frames ride this same stdout stream, tagged with a
    // top-level `agentId`. They are not this session's conversation and must
    // never be folded into it: verified live, a two-subagent turn put the
    // dispatch prompts on the wire as `user.message` (rendering as messages the
    // user never typed), and the subagents' `view` calls and their whole reports
    // as the parent's own text. Claude's subagents are drill-in only for exactly
    // this reason; this keeps copilot's the same.
    //
    // The `subagent.*` lifecycle frames carry an `agentId` too, and those ARE
    // ours to read — they are the row itself, not the row's conversation.
    if let Some(agent_id) = child_agent_id(event, ty) {
        return child_activity(agent_id, ty, &data);
    }

    match ty {
        // The org-policy refusal the scout hit: the CLI reports it as a
        // *warning* on an otherwise clean stream. Putting it in the chat is
        // the "announce, never silently degrade" rule — a facade-less session
        // must not look like a working one.
        "session.warning" => {
            let msg = data
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("copilot session warning");
            let kind = data.get("warningType").and_then(Value::as_str);
            if kind == Some("policy") {
                // The turn goes on without them.
                out.push(AgentUpdate::SideError(msg.to_string()));
            } else {
                tracing::debug!(warning = %msg, ?kind, "copilot session warning");
            }
        }

        // A turn has started producing output.
        "assistant.turn_start" => out.push(AgentUpdate::Busy),

        // Streaming assistant text.
        "assistant.message_delta" => {
            if let Some(text) = data.get("deltaContent").and_then(Value::as_str) {
                if !text.is_empty() {
                    out.push(AgentUpdate::Busy);
                    out.extend(message_id(&data));
                    out.push(AgentUpdate::AssistantText(text.to_string()));
                }
            }
        }

        // Whole-message event. Text is NOT taken here (the deltas already
        // carried it); the driver reconciles a delta-less message itself.
        "assistant.message" => out.push(AgentUpdate::Busy),

        // A tool call is starting. `arguments` is the complete argument object
        // (the `assistant.tool_call_delta` frames are partial JSON fragments and
        // are ignored). MCP tools carry `mcpServerName`/`mcpToolName` too;
        // `toolName` is already the qualified `<server>-<tool>` id, which is
        // what the GUI's tool cards key on.
        "tool.execution_start" => {
            let id = data
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = data
                .get("toolName")
                .and_then(Value::as_str)
                .or_else(|| data.get("toolTitle").and_then(Value::as_str))
                .unwrap_or("tool")
                .to_string();
            let input = data.get("arguments").cloned().unwrap_or(Value::Null);
            out.push(AgentUpdate::Busy);
            out.push(AgentUpdate::ToolUse { id, name, input });
        }

        // A tool call finished. `success:false` carries `error.message` — this
        // is where a path-confinement refusal lands
        // ("Permission denied and could not request permission from user").
        "tool.execution_complete" => {
            let tool_use_id = data
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            // `success` is explicitly `false` on failure; treat a missing flag
            // as success so an unknown shape doesn't paint every result red.
            let is_error = data.get("success").and_then(Value::as_bool) == Some(false);
            let content = tool_result_text(&data).unwrap_or_default();
            out.push(AgentUpdate::ToolResult {
                tool_use_id,
                content,
                is_error,
            });
        }

        // Per-model-call token usage + the model's real context window. Both
        // `model.turn_started` and `model.model_call_started` carry `modelInfo`;
        // only `model.model_call_success` carries the usage numbers.
        "model.turn_started"
        | "model.model_call_started"
        | "model.model_call_success"
        | "model.turn_ended" => {
            if let Some(u) = usage_from(&data) {
                out.push(u);
            }
        }

        // Copilot's sub-agents. The `task` tool spawns one and the CLI reports
        // its whole lifecycle on dedicated events carrying a stable `agentId`
        // — verified live against v1.0.81 (see
        // `testdata/copilot-subagent-capture.jsonl`), which is why this is a
        // structural mapping and not a guess at a tool name.
        //
        // `subagent.configured` is deliberately absent: it repeats the model
        // `subagent.started` already carried and names nothing new.
        "subagent.started" | "subagent.completed" => {
            if let Some(update) = subagent_from(&data, event, ty) {
                out.push(AgentUpdate::Subagent(update));
            }
        }

        // The second, independent "that agent is no longer running" signal: the
        // CLI tells the MODEL an agent went idle through a system notification
        // carrying the same `agentId`. Taken as well as `subagent.completed`
        // because a row that never closes holds its parent busy forever (the
        // failure 6d795cc2 fixed on the codex path) — and closing is the
        // self-healing direction, since a later `started` re-opens the row.
        "system.notification" => {
            if let Some(update) = subagent_from_notification(&data) {
                out.push(AgentUpdate::Subagent(update));
            }
        }

        // Copilot's plan is NOT on the wire. `session.todos_changed` is a
        // content-free ping (`data: {}` on every one of the 6 seen in a live
        // plan-shaped run) because the todos themselves live in a SQLite table
        // the `sql` tool writes — see [`session_todos`], which the driver reads
        // when this fires. The payload probe stays anyway: it costs nothing and
        // is what would light up if a future version started carrying them.
        "session.todos_changed" => {
            if let Some(plan) = super::plan_from_value(&data) {
                out.push(AgentUpdate::Plan(plan));
            }
        }

        _ => {}
    }

    out
}

/// The message a frame's text is of. Two can follow each other with nothing
/// between them.
fn message_id(data: &Value) -> Option<AgentUpdate> {
    let id = data.get("messageId").and_then(Value::as_str)?;
    (!id.is_empty()).then(|| AgentUpdate::Message(id.to_owned()))
}

/// The sub-agent a frame belongs to, when it is a sub-agent's *own* activity
/// rather than this session's.
///
/// `subagent.*` frames are excluded: they also carry `agentId`, but they are the
/// parent telling us about the child's lifecycle, which [`subagent_from`] reads.
fn child_agent_id<'a>(event: &'a Value, ty: &str) -> Option<&'a str> {
    if ty.starts_with("subagent.") {
        return None;
    }
    event
        .get("agentId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// What a sub-agent's own frame contributes: at most a "what is it doing right
/// now" line on its row, and never a conversation item.
///
/// Only `tool.execution_start` produces an update, and the reason is the row's
/// status. [`SubagentUpdate`] carries a status unconditionally, so any update
/// re-asserts one — and a frame that arrived after the agent's
/// `subagent.completed` would re-open a closed row and hold the parent busy
/// forever (the exact failure 6d795cc2 fixed elsewhere). A tool cannot START
/// after its agent has finished, so that one frame is safe to call `Running`;
/// the rest are simply suppressed.
fn child_activity(agent_id: &str, ty: &str, data: &Value) -> Vec<AgentUpdate> {
    if ty != "tool.execution_start" {
        return Vec::new();
    }
    let name = data
        .get("toolName")
        .and_then(Value::as_str)
        .or_else(|| data.get("toolTitle").and_then(Value::as_str))
        .unwrap_or("tool")
        .to_string();
    vec![AgentUpdate::Subagent(SubagentUpdate {
        id: agent_id.to_string(),
        agent_type: None,
        status: SubagentStatus::Running,
        description: None,
        tool_use_id: None,
        model: None,
        last_tool_summary: data
            .get("arguments")
            .and_then(|a| a.get("description"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        last_tool_name: Some(name),
    })]
}

/// A `subagent.started` / `subagent.completed` frame → the subagent row it
/// describes.
///
/// The `agentId` is a TOP-LEVEL field on these frames, not part of `data` —
/// that asymmetry is the one thing here worth remembering, and it is why this
/// takes the whole event as well as its data. Without an id there is no row to
/// key, so an idless frame is dropped rather than invented.
///
/// `agentName` is the agent's TYPE (`explore`, or a `.github/agents` name);
/// `agentDisplayName` is the caller's label for this particular dispatch
/// (`explore-a.ts`), which is what the row's description should read. Both were
/// present on every frame in the live capture.
fn subagent_from(data: &Value, event: &Value, ty: &str) -> Option<SubagentUpdate> {
    let id = event
        .get("agentId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let status = if ty == "subagent.completed" {
        SubagentStatus::Complete
    } else {
        SubagentStatus::Running
    };
    Some(SubagentUpdate {
        id,
        // `agentType` and `agentName` are the same value on the wire; take
        // either, and fall back to the tool that spawns them rather than to the
        // shared default, which spells a different provider's name.
        agent_type: Some(
            data.get("agentType")
                .and_then(Value::as_str)
                .or_else(|| data.get("agentName").and_then(Value::as_str))
                .unwrap_or("task")
                .to_string(),
        ),
        status,
        description: data
            .get("agentDescription")
            .and_then(Value::as_str)
            .or_else(|| data.get("agentDisplayName").and_then(Value::as_str))
            .map(str::to_owned),
        // The id of the `task` tool call that spawned it — this is what nests
        // the row under its own tool card in the GUI.
        tool_use_id: data
            .get("toolCallId")
            .and_then(Value::as_str)
            .map(str::to_owned),
        model: data.get("model").and_then(Value::as_str).map(str::to_owned),
        last_tool_name: None,
        // Only the completion frame has anything to summarize; a running agent's
        // inner tool calls are not reported to the parent's stream at all.
        last_tool_summary: (status == SubagentStatus::Complete)
            .then(|| completion_summary(data))
            .flatten(),
    })
}

/// The one-line tally on a `subagent.completed` frame ("1 tool call · 11,981
/// tokens · 4.8s"), or `None` when it carried no numbers.
fn completion_summary(data: &Value) -> Option<String> {
    let calls = data.get("totalToolCalls").and_then(Value::as_u64);
    let tokens = data.get("totalTokens").and_then(Value::as_u64);
    let secs = data
        .get("durationMs")
        .and_then(Value::as_u64)
        .map(|ms| ms as f64 / 1000.0);
    let mut parts = Vec::new();
    if let Some(n) = calls {
        parts.push(format!("{n} tool call{}", if n == 1 { "" } else { "s" }));
    }
    if let Some(n) = tokens {
        parts.push(format!("{n} tokens"));
    }
    if let Some(s) = secs {
        parts.push(format!("{s:.1}s"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// A `system.notification` whose `kind` says an agent went idle → close that
/// agent's row. Every other notification kind is ignored.
fn subagent_from_notification(data: &Value) -> Option<SubagentUpdate> {
    let kind = data.get("kind")?;
    if kind.get("type").and_then(Value::as_str) != Some("agent_idle") {
        return None;
    }
    let id = kind
        .get("agentId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    Some(SubagentUpdate {
        id,
        agent_type: kind
            .get("agentType")
            .and_then(Value::as_str)
            .map(str::to_owned),
        status: SubagentStatus::Complete,
        description: kind
            .get("description")
            .and_then(Value::as_str)
            .or_else(|| kind.get("displayName").and_then(Value::as_str))
            .map(str::to_owned),
        tool_use_id: None,
        model: None,
        last_tool_name: None,
        last_tool_summary: None,
    })
}

/// Copilot's todo list — its plan — as of right now, read out of the session's
/// own SQLite database.
///
/// Copilot does not put its plan on the wire. What it has instead is a
/// per-session SQLite db with a `todos` table already created in it, which the
/// model mutates through the ordinary `sql` tool; the CLI's system prompt
/// documents the table by name and tells the agent to track work in it. All the
/// wire carries is `session.todos_changed`, a ping with an empty `data` (see
/// [`translate`]). So the plan is read here, from the file, when that ping says
/// it changed.
///
/// The db is `~/.copilot/session-state/<session-id>/session.db`, and the
/// session id is the uuid *we* pinned with `--session-id` — so no discovery,
/// no globbing, and no ambiguity about which session's plan this is. Opened
/// read-only, and every failure (no home dir, no db yet, a schema without the
/// table) is `None`, which the caller treats as "nothing to say about the
/// plan" rather than as an error: this is an enrichment path, and a session
/// whose agent never wrote a todo has no db table rows and must not look broken.
fn session_todos(session_id: &str, env: &HashMap<String, String>) -> Option<Plan> {
    todos_at(&state_dir(session_id, env)?.join("session.db"))
}

/// Where Copilot, started with `env`, keeps session `session_id`.
fn state_dir(session_id: &str, env: &HashMap<String, String>) -> Option<PathBuf> {
    let home = match env.get("COPILOT_HOME") {
        Some(home) => Some(PathBuf::from(home)),
        None => std::env::var_os("COPILOT_HOME").map(PathBuf::from),
    };
    let home = match home.filter(|home| !home.as_os_str().is_empty()) {
        Some(home) => home,
        None => BaseDirs::new()?.home_dir().join(".copilot"),
    };
    Some(home.join("session-state").join(session_id))
}

/// Whether Copilot still has the conversation of `session_id`.
pub(crate) fn remembers(session_id: &str, env: &HashMap<String, String>) -> bool {
    state_dir(session_id, env).is_some_and(|dir| dir.is_dir())
}

/// What the chat says when Copilot no longer has the conversation it is of.
const LOST_MEMORY: &str =
    "This is a new Copilot conversation. The agent does not remember what was said before.";

/// Read the `todos` table out of one copilot session db. Split from
/// [`session_todos`] so the query — and the assumption that copilot's own
/// column names are `title` and `status` — is testable against a db built from
/// the CLI's verbatim schema.
fn todos_at(path: &std::path::Path) -> Option<Plan> {
    if !path.exists() {
        return None;
    }
    // read_only is not just hygiene: opening read-write would create/alter the
    // file the CLI owns, and a `-p` process may be writing it this instant.
    let conn = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .ok()?;
    let mut stmt = conn
        .prepare("SELECT title, status FROM todos ORDER BY rowid")
        .ok()?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?.unwrap_or_default(),
            ))
        })
        .ok()?
        .filter_map(Result::ok)
        .collect::<Vec<_>>();
    plan_from_todo_rows(&rows)
}

/// `(title, status)` rows from the `todos` table → a [`Plan`]. Pure, so the
/// status vocabulary is testable without a database.
///
/// Copilot's statuses are `pending` / `in_progress` / `done` / `blocked` (the
/// table's own CHECK constraint). The first three land exactly on
/// [`PlanStatus`] via `from_wire`; `blocked` has no equivalent and falls
/// through to `Pending`, which is the honest reading — it is not in progress
/// and it is certainly not done.
fn plan_from_todo_rows(rows: &[(String, String)]) -> Option<Plan> {
    let steps: Vec<PlanStep> = rows
        .iter()
        .filter(|(title, _)| !title.trim().is_empty())
        .map(|(title, status)| PlanStep {
            content: title.clone(),
            status: PlanStatus::from_wire(status),
            active_form: None,
        })
        .collect();
    (!steps.is_empty()).then_some(Plan {
        steps,
        updated_at: None,
    })
}

/// The human-readable text of a `tool.execution_complete`: the result content
/// on success, the error message on failure.
fn tool_result_text(data: &Value) -> Option<String> {
    if let Some(err) = data
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
    {
        let code = data
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(Value::as_str);
        return Some(match code {
            Some(code) => format!("{err} ({code})"),
            None => err.to_string(),
        });
    }
    let result = data.get("result")?;
    result
        .get("content")
        .and_then(Value::as_str)
        .or_else(|| result.get("detailedContent").and_then(Value::as_str))
        .map(str::to_owned)
        .or_else(|| Some(result.to_string()))
}

/// Pull a [`AgentUpdate::Usage`] out of a `model.*` event's `data`.
///
/// Two independent things live in here and either can be absent:
///   * `modelInfo.capabilities.limits.max_context_window_tokens` — Copilot's own
///     window for the model it actually used (e.g. 144000 for
///     `claude-haiku-4.5`, which is Copilot's number, not Anthropic's);
///   * `responseChunk.usage` — real `prompt_tokens` / `completion_tokens` /
///     `prompt_tokens_details.cached_tokens` for THIS model call. Per-call, not
///     cumulative (two calls in one turn reported 17515 then 17997 prompt
///     tokens), hence [`UsageAcc::additive`] in the driver.
///
/// `context_tokens` is the call's `prompt_tokens`: the input/cache side that is
/// actually resident when the call begins. `total_tokens` also includes this
/// call's output (and provider reasoning detail), neither of which belongs in
/// the active numerator until a later call sends it back as prompt input. This
/// is the same convention as Claude and Codex.
fn usage_from(data: &Value) -> Option<AgentUpdate> {
    let model = data
        .get("model")
        .and_then(Value::as_str)
        .or_else(|| data.pointer("/modelCall/model").and_then(Value::as_str))
        .map(str::to_owned);
    let context_window = data
        .pointer("/modelInfo/capabilities/limits/max_context_window_tokens")
        .and_then(Value::as_u64);
    let usage = data.pointer("/responseChunk/usage");
    let input = usage
        .and_then(|u| u.get("prompt_tokens"))
        .and_then(Value::as_u64);
    let output = usage
        .and_then(|u| u.get("completion_tokens"))
        .and_then(Value::as_u64);
    let cached = usage
        .and_then(|u| u.pointer("/prompt_tokens_details/cached_tokens"))
        .and_then(Value::as_u64);
    let context_tokens = input;

    if model.is_none() && context_window.is_none() && input.is_none() && output.is_none() {
        return None;
    }
    Some(AgentUpdate::Usage {
        model,
        input_tokens: input,
        output_tokens: output,
        cached_input_tokens: cached,
        // AI credits, not dollars — see the module doc. `UsageAcc::estimate_costs`
        // fills this in from the pricing table.
        cost_usd: None,
        context_tokens,
        context_window,
    })
}

/// Tracks how much of each assistant message the streamed deltas have already
/// carried, so a message whose deltas never arrived can still be rendered
/// without double-rendering the ones whose deltas did.
///
/// This is the one piece of per-turn state the translation needs, kept out of
/// [`translate`] so that stays pure — and kept public so the wire-capture
/// replay test drives the real reconciliation rather than a copy of it.
#[derive(Default)]
pub struct TextReconciler {
    streamed: std::collections::HashMap<String, String>,
}

impl TextReconciler {
    /// Feed one event. Returns the assistant text that [`translate`] did NOT
    /// already emit for it — always `None` for a delta (translate emits those),
    /// and `Some(tail)` for a whole message the deltas didn't cover.
    pub fn observe(&mut self, event: &Value) -> Option<String> {
        let ty = event.get("type").and_then(Value::as_str)?;
        // The SECOND door into the parent's conversation, and it has to be shut
        // too: a sub-agent's `assistant.message` reaches here with text
        // `translate` deliberately dropped, and reconciling it would emit the
        // child's whole report as the parent's — the exact leak the routing in
        // `translate` exists to stop. See [`child_agent_id`].
        if child_agent_id(event, ty).is_some() {
            return None;
        }
        let data = event.get("data")?;
        match ty {
            "assistant.message_delta" => {
                let id = data.get("messageId").and_then(Value::as_str)?;
                let text = data.get("deltaContent").and_then(Value::as_str)?;
                self.streamed
                    .entry(id.to_string())
                    .or_default()
                    .push_str(text);
                None
            }
            "assistant.message" => {
                let id = data
                    .get("messageId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let full = data.get("content").and_then(Value::as_str).unwrap_or("");
                let seen = self.streamed.get(id).map(String::as_str).unwrap_or("");
                let tail = message_tail(seen, full)?;
                self.streamed
                    .entry(id.to_string())
                    .or_default()
                    .push_str(&tail);
                Some(tail)
            }
            _ => None,
        }
    }
}

/// The part of a whole-message `content` that the streamed deltas did not
/// already carry. `None` when the deltas covered it (the normal path).
///
/// Exists so a non-streaming turn still renders: if `--stream` is off, or a
/// model emits its message in one shot, no `assistant.message_delta` ever
/// arrives and the text would otherwise be dropped entirely.
pub fn message_tail(streamed: &str, full: &str) -> Option<String> {
    if full.is_empty() {
        return None;
    }
    match full.strip_prefix(streamed) {
        // Deltas covered the whole message.
        Some("") => None,
        Some(tail) => Some(tail.to_string()),
        // The deltas didn't prefix the message (shouldn't happen). Emitting the
        // whole message would duplicate; emitting nothing loses text only when
        // we already showed something. Prefer no duplication.
        None if !streamed.is_empty() => None,
        None => Some(full.to_string()),
    }
}

// ── Turn outcome: the Idle-collapse guard ───────────────────────────────────

/// What one `copilot -p` process reported about the turn it just ran.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TurnReport {
    /// Everything the child wrote to stderr, trimmed.
    pub stderr: String,
    /// `exitCode` from the terminal `result` event, when one arrived at all.
    pub result_exit_code: Option<i64>,
    /// The process's own exit status, `None` if it was killed by a signal.
    pub process_exit_code: Option<i32>,
    /// Did the turn produce anything at all — assistant text or a tool call?
    pub produced_output: bool,
    /// The turn was interrupted on purpose (the user hit stop) — an incomplete
    /// turn is the expected outcome, not a failure.
    pub interrupted: bool,
    /// Our MCP servers already reported as not attached this turn.
    pub missing_servers: Vec<String>,
}

/// The updates that close out one turn.
///
/// **A failed turn must never collapse to a bare `Idle`.** Copilot makes that
/// easy to get wrong in a way Codex does not: a hard refusal can print prose to
/// stderr and still exit 0, with clean JSONL on stdout carrying no error event
/// at all. So success is proved, not assumed — every one of these must hold:
///
///   * the terminal `result` event arrived (its absence means the process died
///     mid-turn — the "exited 0 with a stderr refusal" shape has no `result`);
///   * `result.exitCode == 0`;
///   * the process exit status is 0;
///   * the turn produced assistant text or a tool call.
///
/// What stderr says is the reason when one does not, and only logged when all
/// do: the CLI also writes there how long it took to unpack itself.
///
/// `Idle` is still emitted last in every case, because the session has to
/// return to `Input` whatever happened — but it rides *behind* the `Error`, so
/// `apply_updates` records the failure in the conversation before releasing the
/// pane.
pub fn turn_outcome(report: &TurnReport) -> Vec<AgentUpdate> {
    let mut out = Vec::new();
    if report.interrupted {
        return vec![AgentUpdate::Idle];
    }
    let done = report.result_exit_code == Some(0)
        && report.process_exit_code.unwrap_or(0) == 0
        && report.produced_output;
    if done {
        if !report.stderr.is_empty() {
            tracing::debug!(stderr = %report.stderr, "copilot finished a turn and wrote to stderr");
        }
    } else if !report.stderr.is_empty() {
        out.push(AgentUpdate::Error(report.stderr.clone()));
    } else if report.result_exit_code.is_none() {
        out.push(AgentUpdate::Error(match report.process_exit_code {
            Some(code) if code != 0 => format!(
                "copilot exited with status {code} before completing the turn (no `result` event)"
            ),
            Some(_) => "copilot exited without completing the turn (no `result` event)".to_string(),
            None => "copilot was killed before completing the turn".to_string(),
        }));
    } else if report.result_exit_code != Some(0) {
        let code = report.result_exit_code.unwrap_or_default();
        out.push(AgentUpdate::Error(format!(
            "copilot reported the turn failed (exitCode {code})"
        )));
    } else if report.process_exit_code.unwrap_or(0) != 0 {
        let code = report.process_exit_code.unwrap_or_default();
        out.push(AgentUpdate::Error(format!(
            "copilot exited with status {code}"
        )));
    } else {
        out.push(AgentUpdate::Error(
            "copilot finished the turn without producing any output".to_string(),
        ));
    }
    out.push(AgentUpdate::Idle);
    out
}

// ── Argv + MCP config ───────────────────────────────────────────────────────

/// Everything the argv builder needs for one turn.
pub struct TurnArgs<'a> {
    pub prompt: &'a str,
    pub session_id: &'a str,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub yolo: bool,
    /// Path to the `--additional-mcp-config` file, when this session has one.
    pub mcp_config: Option<&'a std::path::Path>,
    /// Names of the workspacer MCP servers registered in that config
    /// (`expected_mcp_servers`). Each becomes an `--allow-tool <name>` grant —
    /// see `turn_argv` for why the session is unusable without them.
    pub mcp_servers: &'a [String],
    /// The profile's extra argv, appended verbatim after everything above.
    pub extra_args: &'a [String],
}

/// Build the argv for one `copilot -p` turn (the binary itself is argv[0]'s
/// job, not this function's — it returns arguments only, so it stays pure and
/// testable).
///
/// Three refusals are baked in and are not configurable:
///   * **`--share` / `--share-gist` are never passed.** `--share-gist` writes
///     the whole session transcript to a secret GitHub gist; a dispatched
///     worker quietly gisting a private repo's session is a real leak.
///   * **`--remote` / `--remote-export` are never passed, and `--no-remote
///     --no-remote-export` are passed explicitly**, so a workspacer-owned
///     session can't be driven from or exported to github.com even if a user
///     default turned remote control on.
///   * **`--no-auto-update`.** Copilot auto-updates by default; a daemon-spawned
///     turn must not swap its own binary out from under a running fleet (and on
///     a read-only install prefix it fails noisily every launch).
pub fn turn_argv(args: &TurnArgs<'_>) -> Vec<String> {
    let mut argv: Vec<String> = vec![
        "-p".into(),
        args.prompt.to_string(),
        "--output-format".into(),
        "json".into(),
        // One session id across every turn's process: creates it on the first
        // turn, resumes it on every later one (verified live).
        "--session-id".into(),
        args.session_id.to_string(),
        // See the doc comment: never let a managed session escape to github.com
        // or rewrite its own launcher.
        "--no-remote".into(),
        "--no-remote-export".into(),
        "--no-auto-update".into(),
        // `-p` cannot ask the user anything (the CLI says so itself in a denied
        // tool's error), so leaving the native `ask_user` tool enabled only
        // gives the model a tool that always fails. Structured questions are
        // served by the workspacer_ask MCP endpoint instead.
        "--no-ask-user".into(),
        // Colour codes would end up inside conversation text.
        "--no-color".into(),
    ];
    // `auto` is the CLI's own default; passing it explicitly is harmless but
    // passing an empty/blank override would be a hard error, so filter both.
    if let Some(model) = args.model.map(str::trim).filter(|m| !m.is_empty()) {
        argv.push("--model".into());
        argv.push(model.to_string());
    }
    if let Some(effort) = args.effort.map(str::trim).filter(|e| !e.is_empty()) {
        argv.push("--effort".into());
        argv.push(effort.to_string());
    }
    if args.yolo {
        // `--allow-all` == `--allow-all-tools --allow-all-paths --allow-all-urls`.
        // Without it tools still run, but writes/reads stay inside the cwd tree
        // (verified): that confinement IS the `ask` tier for this provider.
        argv.push("--allow-all".into());
    }
    if let Some(path) = args.mcp_config {
        argv.push("--additional-mcp-config".into());
        argv.push(format!("@{}", path.display()));
        // WITHOUT THIS THE FACADE IS DECORATIVE. `-p` mode cannot ask the user
        // anything, so an MCP tool call that is merely *unapproved* is not
        // parked — it is hard-denied, `{"code":"denied","message":"Permission
        // denied and could not request permission from user"}`. Verified live
        // against CLI 1.0.81: the same prompt against the same server returns
        // the tool result with an allow grant and that error without one. So a
        // non-yolo Copilot session registered the workspacer facade, connected
        // to it, listed its tools — and then could not call a single one. For a
        // FLEET MANAGER that is the whole role: `spawn_agent` denied every
        // time, by a session that otherwise looks perfectly healthy.
        //
        // The grant is per SERVER NAME (`--allow-tool 'MyMCP'` allows all of
        // that server's tools, per the CLI's own `--help` examples), so it
        // names only the servers we registered — `workspacer` and
        // `workspacer_ask`. It is NOT `--allow-all`: verified in the same run
        // that a session with only this grant still had a read outside its cwd
        // denied. That is the point — it lifts the facade out of the deny-by-
        // default tier and leaves the ask tier's path confinement exactly where
        // it was. The Claude twin is `--allowedTools mcp__workspacer` in
        // managedSpawn.ts.
        for server in args.mcp_servers {
            argv.push("--allow-tool".into());
            argv.push(server.clone());
        }
    }
    // The profile's own argv last. Nothing above is negotiable — the three
    // refusals in the doc comment are baked in and appear earlier, so an
    // extra arg cannot un-say `--no-remote`.
    argv.extend(args.extra_args.iter().cloned());
    argv
}

/// The `--additional-mcp-config` document for a session: the supervisor facade
/// (when this session has one) plus the per-session AskUserQuestion endpoint.
///
/// Copilot takes MCP servers as a **flag**, which is a strictly better seam
/// than any other provider we drive: OpenCode needs a config file written into
/// the project dir before launch, Codex needs a config override, Pi has no MCP
/// client at all. Nothing is persisted into the user's `~/.copilot/mcp-config.json`
/// — this file is session-scoped by construction.
///
/// The explicit `timeout` matches the ask endpoint's own 6h answer window: a
/// question can legitimately wait on a human for hours, and an MCP client's
/// default request timeout would kill it the moment it parked.
pub fn mcp_config(facade_url: Option<&str>, ask_url: Option<&str>) -> Option<Value> {
    let mut servers = serde_json::Map::new();
    if let Some(url) = facade_url {
        servers.insert(
            "workspacer".into(),
            serde_json::json!({
                "type": "http",
                "url": url,
                "tools": ["*"],
                "timeout": workspacer_kernel::AGENT_TOOL_SECONDS * 1000,
            }),
        );
    }
    if let Some(url) = ask_url {
        servers.insert(
            "workspacer_ask".into(),
            serde_json::json!({
                "type": "http",
                "url": url,
                "tools": ["*"],
                "timeout": 21_600_000u64, // ms — 6h, the ask endpoint's answer window
            }),
        );
    }
    if servers.is_empty() {
        return None;
    }
    Some(Value::Object(
        [("mcpServers".to_string(), Value::Object(servers))]
            .into_iter()
            .collect(),
    ))
}

/// The per-session ask endpoint URL, or None when the daemon's HTTP API isn't
/// up (unit tests).
fn ask_url(session_id: &str) -> Option<String> {
    let api_base = crate::daemon::API_BASE.get()?;
    Some(format!("{api_base}/mcp/ask/{session_id}"))
}

/// Materialize the session's MCP config next to the other per-session sinks.
/// Kept out of the project tree (unlike OpenCode's `opencode.json`) so a stale
/// per-session URL can never leak into a repo or outlive the session there.
fn write_mcp_config(session_id: &str, doc: &Value) -> Option<std::path::PathBuf> {
    let path = std::env::temp_dir().join(format!("workspacer-copilot-mcp-{session_id}.json"));
    let text = serde_json::to_string(doc).ok()?;
    match std::fs::write(&path, text) {
        Ok(()) => Some(path),
        Err(err) => {
            tracing::warn!(
                ?err,
                session = %session_id,
                "writing the copilot MCP config failed; the facade + ask tools will be unavailable"
            );
            None
        }
    }
}

/// Names of the MCP servers we asked Copilot to load, so the driver can check
/// `session.mcp_servers_loaded` and complain loudly if one didn't attach.
fn expected_mcp_servers(doc: &Value) -> Vec<String> {
    doc.get("mcpServers")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default()
}

/// Which of the servers we registered are missing (or failed) in a
/// `session.mcp_servers_loaded` event.
///
/// A `pending` one is still connecting, not missing: current CLIs send this
/// event first and settle each server with a `session.mcp_server_status_changed`
/// (see [`failed_mcp_server`]).
///
/// Copilot's capability surface is the only one in the fleet that is **not
/// determinable at build or spawn time**: an org policy can disable third-party
/// MCP servers, and when it does the CLI simply reports `servers: []` and keeps
/// going. A facade-less supervisor would then look exactly like a working one.
/// Pure so the "announce, never silently degrade" rule can be tested.
pub fn missing_mcp_servers(expected: &[String], event_data: &Value) -> Vec<String> {
    let loaded: Vec<(&str, &str)> = event_data
        .get("servers")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|s| {
                    Some((
                        s.get("name").and_then(Value::as_str)?,
                        s.get("status").and_then(Value::as_str).unwrap_or("unknown"),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    expected
        .iter()
        .filter(|want| {
            !loaded
                .iter()
                .any(|(name, status)| *name == want.as_str() && attaching(status))
        })
        .cloned()
        .collect()
}

fn attaching(status: &str) -> bool {
    matches!(status, "connected" | "pending")
}

/// The registered server a `session.mcp_server_status_changed` event says did
/// not connect after all.
fn failed_mcp_server(expected: &[String], event_data: &Value) -> Option<String> {
    let name = event_data.get("serverName").and_then(Value::as_str)?;
    let status = event_data.get("status").and_then(Value::as_str)?;
    (!attaching(status) && expected.iter().any(|want| want == name)).then(|| name.to_owned())
}

/// Whether a `session.mcp_servers_loaded` or `…_status_changed` event says
/// that Copilot tried to connect to the server `name` and failed.
fn could_not_connect(name: &str, event_data: &Value) -> bool {
    let servers = event_data.get("servers").and_then(Value::as_array);
    let of = |server: &&Value| server["name"] == name || server["serverName"] == name;
    let server = match servers {
        Some(servers) => servers.iter().find(of),
        None => Some(event_data).filter(of),
    };
    server.is_some_and(|server| server["status"] == "failed")
}

/// What the chat says of registered servers that did not attach.
fn missing_servers_text(names: &[String], failed: bool) -> String {
    let names = names.join(", ");
    if failed {
        return format!(
            "Copilot could not connect to Workspacer's tools ({names}). It works without them \
             until a later message connects."
        );
    }
    format!(
        "workspacer MCP server(s) did not attach to this Copilot session: {names}. \
         GitHub Copilot's org policy can disable third-party MCP servers; \
         without them this agent has no workspacer tools (no supervisor \
         dispatch, no structured questions)."
    )
}

// ── Provider port ───────────────────────────────────────────────────────────

/// Copilot's [`ProviderAdapter`](super::adapter::ProviderAdapter): one
/// `copilot -p` process per turn, launched with the spawn's profile env.
pub struct CopilotAdapter;

/// The one Copilot adapter, returned by [`super::adapter::managed_adapter`].
pub static ADAPTER: CopilotAdapter = CopilotAdapter;

impl super::adapter::ProviderAdapter for CopilotAdapter {
    fn provider(&self) -> crate::session::state::Provider {
        crate::session::state::Provider::Copilot
    }

    /// Copilot has no system-prompt channel wired: the first prompt
    /// carries them.
    fn prepends_instructions(&self) -> bool {
        true
    }

    // GitHub Copilot CLI. One `copilot -p` process per TURN (not per
    // session): `--session-id <uuid>` both creates and resumes, so the
    // conversation survives across processes and across daemon restarts
    // without a sidecar. See the module docs for why `-p` over `--acp`.
    fn spawn(&self, launch: super::adapter::ManagedLaunch<'_>) {
        let payload = launch.payload;
        spawn_session(
            launch.store.clone(),
            launch.conv.clone(),
            SpawnConfig {
                session_id: launch.session_id.to_string(),
                cwd: payload.cwd.clone(),
                bin: launch.bin,
                model: payload.model.clone(),
                effort: payload.effort.clone(),
                yolo: payload.yolo,
                facade: launch.facade,
                used: launch.used,
                extras: SpawnExtras {
                    env: payload.env.clone(),
                    extra_args: payload.extra_args.clone(),
                    skill_roots: payload.skill_roots.clone(),
                    ..Default::default()
                },
            },
        )
    }

    fn honours_spawn_env(&self) -> bool {
        true
    }

    fn lists_models(&self) -> bool {
        true
    }

    fn list_models<'a>(
        &self,
        bin: &'a str,
        cwd: &'a str,
    ) -> super::adapter::BoxFuture<'a, anyhow::Result<Vec<ModelInfo>>> {
        Box::pin(list_models(bin, cwd))
    }
}

// ── Live driver ─────────────────────────────────────────────────────────────

/// Everything `spawn_session` needs. A struct rather than eight positional
/// arguments, matching `claude_stream::SpawnConfig`. Serialized into the
/// session's [`Dormant`] record (owner-only, like the env it already carries
/// to every turn), so a later engine can carry the session on.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct SpawnConfig {
    pub session_id: String,
    pub cwd: String,
    pub bin: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub yolo: bool,
    pub facade: Facade,
    /// What the session used in its earlier lives.
    #[serde(default)]
    pub used: crate::session::state::Used,
    /// The profile's `COPILOT_HOME` and the auth-token variable it references,
    /// plus any extra argv. Carried, not interpreted — see [`SpawnExtras`].
    ///
    /// Copilot is the one harness where the config root is NOT the account:
    /// `copilot login` puts its token in the OS credential store, so a second
    /// `COPILOT_HOME` shares the first one's login and the second IDENTITY has
    /// to come from `COPILOT_GITHUB_TOKEN` in the environment. Both arrive
    /// here, and dropping either one is what made a second Copilot account
    /// look configured while running as the first.
    pub extras: SpawnExtras,
}

/// Spawn and drive a Copilot-managed session in the background. Returns
/// immediately; the session's id is already registered in `store` by the
/// caller, so the UI shows it even before the first turn starts a process.
pub fn spawn_session(store: SessionStore, conv: ConversationStore, config: SpawnConfig) {
    start_driver(store, conv, config, None);
}

/// A session a previous engine left: its record and the turn it was running.
struct Revive {
    found: FoundDormant,
    session: SessionRecord,
    turn: Option<Found>,
    replayed: tokio::sync::oneshot::Sender<()>,
}

/// Carry on a Copilot session a previous engine was driving: its settings,
/// its conversation (from the history kept beside its record) and, when a
/// turn was running, that turn's process under its shim, replayed and then
/// followed live. The receiver resolves once all of that is replayed.
pub fn revive_session(
    store: SessionStore,
    conv: ConversationStore,
    found: FoundDormant,
    turn: Option<Found>,
) -> tokio::sync::oneshot::Receiver<()> {
    let (replayed, done) = tokio::sync::oneshot::channel();
    let session: SessionRecord = match serde_json::from_value(found.record.config.clone()) {
        Ok(session) => session,
        Err(error) => {
            tracing::warn!(dir = %found.dir.display(), %error, "copilot session record unreadable; dropping it");
            let _ = std::fs::remove_dir_all(&found.dir);
            return done;
        }
    };
    let config = session.config.clone();
    store.register_managed(&config.session_id, &config.cwd, "copilot");
    store.set_transport(&config.session_id, crate::session::state::Transport::Stream);
    start_driver(
        store,
        conv,
        config,
        Some(Revive {
            found,
            session,
            turn,
            replayed,
        }),
    );
    done
}

fn start_driver(
    store: SessionStore,
    conv: ConversationStore,
    config: SpawnConfig,
    revive: Option<Revive>,
) {
    // Claimed before the task starts: on a restart this driver can outlive its
    // own lifetime and must not tear down a successor.
    let generation = store.claim_generation(&config.session_id);
    let session_id = config.session_id.clone();
    tokio::spawn(async move {
        if let Err(err) = run_session(&store, &conv, &config, revive).await {
            tracing::warn!(?err, session = %session_id, "copilot managed session ended with error");
        }
        if store.deregister_managed(&session_id, generation) {
            conv.forget(&session_id);
        }
        // The MCP config is session-scoped; a leaked file is inert but the URL
        // in it is not, so remove it.
        let _ = std::fs::remove_file(
            std::env::temp_dir().join(format!("workspacer-copilot-mcp-{session_id}.json")),
        );
    });
}

/// What a later engine needs to carry a Copilot session on: the launch
/// config plus the settings changed since.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct SessionRecord {
    config: SpawnConfig,
    model: Option<String>,
    effort: Option<String>,
    yolo: bool,
    instructions_sent: bool,
}

impl SessionRecord {
    fn engine_record(&self) -> EngineRecord {
        EngineRecord {
            session_id: self.config.session_id.clone(),
            provider: "copilot".into(),
            transport: "session".into(),
            config: serde_json::to_value(self).unwrap_or_default(),
        }
    }
}

/// Where the session stands, kept beside its [`Dormant`] record for a later
/// engine: what waits to be sent, whether a turn runs, and what the turns so
/// far used (their processes are gone; Copilot keeps the conversation itself
/// under `--session-id`). One JSON object per line: `{"u": text, "id", "at"}`
/// a message of the user's, `{"s": text}` a turn about to start with it,
/// `{"r": true}` its process runs, `{"n": true}` it never did and the message
/// waits again, `{"e": event}` one of the turn's events, `{"x": true}` it
/// ended.
///
/// What was said is in the saved chat. Only where chats cannot be saved are
/// all events here, and the pane is filled from them; so it is for a session
/// an engine without saved chats left.
const HISTORY_FILE: &str = "history.jsonl";

struct History {
    session: SessionRecord,
    dormant: Option<Dormant>,
    file: Option<std::fs::File>,
    /// The chat is saved: what only it shows is not written here.
    chat_saved: bool,
}

impl History {
    fn new(session: SessionRecord, dormant: Option<Dormant>, chat_saved: bool) -> Self {
        let file = dormant.as_ref().and_then(|dormant| {
            let mut options = std::fs::OpenOptions::new();
            options.create(true).append(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            options.open(dormant.dir().join(HISTORY_FILE)).ok()
        });
        Self {
            session,
            dormant,
            file,
            chat_saved,
        }
    }

    fn line(&mut self, value: Value) {
        use std::io::Write;
        if let Some(file) = self.file.as_mut() {
            let mut line = serde_json::to_vec(&value).unwrap_or_default();
            line.push(b'\n');
            if file.write_all(&line).is_err() {
                self.file = None;
            }
        }
    }

    /// The user's message `text`, for the chat. Noted before it is shown: one
    /// that the chat lacks when the engine dies is put there from here.
    fn user(&mut self, text: &str) -> ConversationItem {
        let id = uuid::Uuid::new_v4().to_string();
        let at = crate::providers::updates::now_rfc3339();
        self.line(serde_json::json!({ "u": text, "id": id, "at": at }));
        user_message(text, Some(id), at)
    }

    fn event(&mut self, event: &Value) {
        if !self.chat_saved || is_more_than_chat(event) {
            self.line(serde_json::json!({ "e": event }));
        }
    }

    /// A turn starts: remember the settings it runs with, then mark it.
    fn start(
        &mut self,
        text: &str,
        model: &Option<String>,
        effort: &Option<String>,
        yolo: bool,
        instructions_sent: bool,
    ) {
        let session = &mut self.session;
        if session.model != *model
            || session.effort != *effort
            || session.yolo != yolo
            || session.instructions_sent != instructions_sent
        {
            session.model = model.clone();
            session.effort = effort.clone();
            session.yolo = yolo;
            session.instructions_sent = instructions_sent;
            if let Some(dormant) = &self.dormant {
                dormant.update(&session.engine_record());
            }
        }
        // An engine that did not write `r` lines leaves this one out.
        let at = crate::session::prompt_cache::now_ms();
        self.line(serde_json::json!({ "s": text, "r": false, "at": at }));
    }

    /// The turn's process is up.
    fn runs(&mut self) {
        self.line(serde_json::json!({ "r": true }));
    }

    /// The turn that carried the role instructions never ran.
    fn not_briefed(&mut self) {
        self.session.instructions_sent = false;
        if let Some(dormant) = &self.dormant {
            dormant.update(&self.session.engine_record());
        }
    }

    /// The turn's process never was: its message is the next to be sent.
    fn never_ran(&mut self) {
        self.line(serde_json::json!({ "n": true }));
    }

    fn end(&mut self) {
        self.line(serde_json::json!({ "x": true }));
    }

    /// The session is over: nothing for a later engine to revive.
    fn release(&mut self) {
        self.file = None;
        if let Some(dormant) = self.dormant.take() {
            dormant.release();
        }
    }
}

fn user_message(text: &str, id: Option<String>, at: Option<String>) -> ConversationItem {
    ConversationItem::UserMessage {
        text: text.to_owned(),
        uuid: None,
        receipt_uuid: None,
        message_id: id,
        timestamp: at,
    }
}

/// Whether `event` says something about the session that its chat does not.
fn is_more_than_chat(event: &Value) -> bool {
    matches!(
        event.get("type").and_then(Value::as_str),
        Some("session.todos_changed" | "result")
    ) || translate(event).iter().any(|update| {
        matches!(
            update,
            AgentUpdate::Usage { .. } | AgentUpdate::Subagent(_) | AgentUpdate::Plan(_)
        )
    })
}

/// When `event` happened.
fn time_of(event: &Value) -> Option<String> {
    event
        .get("timestamp")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// What a revived session's history says about where it stood.
#[derive(Default)]
struct Replayed {
    /// Messages shown but not yet sent (queued while a turn ran).
    queued: VecDeque<String>,
    /// A turn was started and never ended.
    in_flight: bool,
    /// Its message, if its process was not seen to run.
    unseen: Option<String>,
    /// A turn before that one ran, and so got the role instructions.
    briefed: bool,
}

/// The turns in a history that an engine without saved chats ran after `last`,
/// the time of the chat's end: only it keeps what was said here. The lines of
/// their starts and of the user's messages, and when the first began.
///
/// A turn that such an engine only finished is not one of them: the chat has
/// its beginning.
fn turns_the_chat_lacks(
    lines: &[Value],
    last: Option<time::OffsetDateTime>,
) -> Option<(String, HashSet<usize>)> {
    use time::format_description::well_known::Rfc3339;
    let mut found: Option<(String, HashSet<usize>)> = None;
    let mut waiting = VecDeque::new();
    let mut said = None;
    for (index, line) in lines.iter().enumerate() {
        if line.get("u").is_some() {
            waiting.push_back(index);
        } else if line.get("n").is_some() {
            if let Some(said) = said.take() {
                waiting.push_front(said);
            }
        } else if line.get("s").is_some() {
            said = waiting.pop_front();
            let rest = lines[index + 1..].iter();
            let events: Vec<&Value> = rest
                .take_while(|line| line.get("s").is_none())
                .filter_map(|line| line.get("e"))
                .collect();
            let began = events.iter().find_map(|event| time_of(event));
            let after = began
                .as_deref()
                .is_some_and(|began| time::OffsetDateTime::parse(began, &Rfc3339).ok() > last);
            if after && events.iter().any(|event| !is_more_than_chat(event)) {
                let began = began.unwrap_or_default();
                let (_, lines) = found.get_or_insert_with(|| (began, HashSet::new()));
                lines.extend(said);
                lines.insert(index);
            }
        }
    }
    // What still waits came after them.
    if let Some((_, lines)) = &mut found {
        lines.extend(waiting);
    }
    found
}

/// Take in a revived session's history: its usage, plan and subagents, and
/// what the chat lacks. That is the user's last message, when the engine died
/// before it was saved; the turns an older engine ran in between; and of a
/// session with no chat it is everything. With
/// `skip_in_flight` the events of an unfinished last turn are left to its
/// shim's journal, and out of the file (they are written again as replayed).
#[allow(clippy::too_many_arguments)]
fn replay_history(
    path: &std::path::Path,
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    expected_servers: &[String],
    env: &HashMap<String, String>,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    skip_in_flight: bool,
) -> Replayed {
    let lines: Vec<Value> = std::fs::read(path)
        .unwrap_or_default()
        .split(|b| *b == b'\n')
        .filter_map(|line| serde_json::from_slice(line).ok())
        .collect();
    let last_start = lines.iter().rposition(|line| line.get("s").is_some());
    let in_flight = last_start.is_some_and(|start| {
        let ends = |line: &Value| line.get("x").is_some() || line.get("n").is_some();
        !lines[start..].iter().any(ends)
    });
    let skip_from = if in_flight && skip_in_flight {
        last_start
    } else {
        None
    };
    let mut replayed = Replayed {
        in_flight,
        ..Replayed::default()
    };
    let show_all = !conv.has_conversation(session_id);
    // All of it is one record: saved whole, or shown again by the next engine.
    let events = if show_all {
        conv.from_source(session_id, HISTORY_FILE)
    } else {
        conv.silent(session_id)
    };
    if show_all {
        events.begin(Step::Said);
    }
    let lacking = if show_all {
        None
    } else {
        turns_the_chat_lacks(&lines, conv.last_time(session_id))
    };
    // One record as well.
    let late = lacking.as_ref().map(|(began, _)| {
        let late = conv.from_source(session_id, &format!("{HISTORY_FILE} {began}"));
        late.begin(Step::Said);
        late
    });
    let lacks = |index: usize| {
        let lacking = lacking.as_ref();
        lacking.is_some_and(|(_, lines)| lines.contains(&index))
    };
    let mut events_to = &events;
    let mut report = TurnReport::default();
    let mut text = TextReconciler::default();
    let mut kept = Vec::new();
    let mut started: Option<String> = None;
    for (index, line) in lines.into_iter().enumerate() {
        let skipped = skip_from.is_some_and(|from| index > from) && line.get("e").is_some();
        if skipped {
            continue;
        }
        if let Some(shown) = line.get("u").and_then(Value::as_str) {
            let of = |key: &str| line.get(key).and_then(Value::as_str).map(str::to_owned);
            let message = user_message(shown, of("id"), of("at"));
            if show_all || lacks(index) || conv.stops_before(session_id, &message) {
                conv.push(session_id, vec![message]);
            }
            replayed.queued.push_back(shown.to_owned());
        } else if line.get("s").is_some() {
            replayed.queued.pop_front();
            replayed.briefed |= started.is_some();
            started = line["s"].as_str().map(str::to_owned);
            // A shim that waited its time for an engine is gone without a
            // trace, so an old line proves nothing.
            let at = line["at"].as_i64().filter(|_| line["r"] == false);
            let limit = crate::agent_shim::orphan_limit().as_millis();
            let recent = at.is_some_and(|at| {
                let since = crate::session::prompt_cache::now_ms() - at;
                u128::try_from(since).is_ok_and(|since| since < limit)
            });
            replayed.unseen = started.clone().filter(|_| recent);
            events_to = late.as_ref().filter(|_| lacks(index)).unwrap_or(&events);
            report = TurnReport::default();
            text = TextReconciler::default();
            note_user_send(store, session_id, cur_mode);
        } else if let Some(event) = line.get("e") {
            events_to.happened_at(time_of(event));
            handle_event(
                store,
                events_to,
                session_id,
                event,
                expected_servers,
                env,
                cur_mode,
                acc,
                &mut report,
                &mut text,
            );
        } else if line.get("r").is_some() {
            replayed.unseen = None;
        } else if line.get("n").is_some() {
            if let Some(text) = started.take() {
                replayed.queued.push_front(text);
            }
        } else if line.get("x").is_some() {
            apply_updates(
                store,
                conv,
                session_id,
                vec![AgentUpdate::Idle],
                cur_mode,
                acc,
            );
        }
        kept.push(line);
    }
    events.end();
    if let Some(late) = late {
        late.end();
    }
    if skip_from.is_some() {
        let mut bytes = Vec::new();
        for line in &kept {
            bytes.extend(serde_json::to_vec(line).unwrap_or_default());
            bytes.push(b'\n');
        }
        let _ = std::fs::write(path, bytes);
    }
    replayed
}

/// The driver loop. Copilot has no server to keep alive: between turns there is
/// no child process at all, so the loop parks on the input channel and spawns a
/// process per message.
async fn run_session(
    store: &SessionStore,
    conv: &ConversationStore,
    config: &SpawnConfig,
    revive: Option<Revive>,
) -> anyhow::Result<()> {
    let session_id = config.session_id.as_str();

    // Session-scoped MCP registration: the supervisor facade (when there is
    // one) plus the AskUserQuestion endpoint for every session — structured
    // questions are baseline parity, not a supervisor feature.
    let mcp_doc = mcp_config(
        config.facade.mcp_url.as_deref(),
        ask_url(session_id).as_deref(),
    );
    let expected_servers = mcp_doc
        .as_ref()
        .map(expected_mcp_servers)
        .unwrap_or_default();
    let mcp_path = mcp_doc
        .as_ref()
        .and_then(|doc| write_mcp_config(session_id, doc));

    // Route user prompts + approval decisions + interrupts + model switches.
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    store.register_managed_input(session_id, tx);
    let (dtx, mut drx) = mpsc::unbounded_channel::<crate::session::ManagedDecision>();
    store.register_managed_decision(session_id, dtx);
    let (itx, mut irx) = mpsc::unbounded_channel::<()>();
    store.register_managed_interrupt(session_id, itx);
    let (mtx, mut mrx) = mpsc::unbounded_channel::<ModelSwitch>();
    store.register_managed_model_switch(session_id, mtx);

    let session = match &revive {
        Some(revive) => revive.session.clone(),
        None => SessionRecord {
            config: config.clone(),
            model: config.model.clone(),
            effort: config.effort.clone(),
            yolo: config.yolo,
            instructions_sent: false,
        },
    };

    // Approval policy, live-switchable. `spawned_yolo: false` because nothing
    // is baked into a long-lived process: every turn is a fresh argv, so
    // yolo→ask takes effect on the next message in both directions.
    let yolo_live = Arc::new(AtomicBool::new(session.yolo));
    store.register_managed_yolo(session_id, yolo_live.clone(), false);

    let mut model = session.model.clone();
    let mut effort = session.effort.clone();
    let mut cur_mode = SessionMode::Input;
    // Copilot's token figures are per model call, not session-cumulative, so
    // they sum (see `usage_from`).
    let mut acc = UsageAcc::new();
    acc.additive();
    acc.count_on_from(config.used.clone());
    // Copilot splits the trustworthy runtime pair across adjacent events:
    // model.turn_started reports modelInfo's window, then model_call_success
    // reports the same model's per-call prompt_tokens. The accumulator requires
    // the model identity to match before correlating them.
    acc.correlate_runtime_window_by_model();
    acc.estimate_costs();
    acc.seed_model(model.as_deref());
    // Role instructions to prepend to the first turn only (supervisors).
    let mut pending_instructions: Option<String> = if session.instructions_sent {
        None
    } else {
        config.facade.instructions.clone()
    };

    // Messages typed while a turn was already running: `-p` has no way to
    // inject mid-turn, so they become the next turn's prompt. The bool records
    // that they were already echoed into the conversation when they arrived.
    let mut queued: VecDeque<(String, bool)> = VecDeque::new();

    // The record a later engine revives this session from (when shims are on),
    // and the history it shows again.
    let mut resumed_turn = None;
    let mut history = match revive {
        Some(revive) => {
            let dormant = Dormant::adopt(&revive.found);
            let replayed = replay_history(
                &dormant.dir().join(HISTORY_FILE),
                store,
                conv,
                session_id,
                &expected_servers,
                &config.extras.env,
                &mut cur_mode,
                &mut acc,
                revive.turn.is_some(),
            );
            queued.extend(replayed.queued.into_iter().map(|text| (text, true)));
            let saved = conv.is_saved(session_id);
            let mut history = History::new(revive.session, Some(dormant), saved);
            match revive.turn {
                Some(turn) if replayed.in_flight => {
                    resumed_turn = Some((turn, revive.replayed));
                }
                turn => {
                    match replayed.unseen {
                        // The previous engine died before the process was up,
                        // and no shim of it is there: it never ran.
                        Some(text) if replayed.in_flight => {
                            history.never_ran();
                            queued.push_front((text, true));
                            if !replayed.briefed {
                                pending_instructions = config.facade.instructions.clone();
                            }
                        }
                        // Its process is gone, and what it said with it.
                        None if replayed.in_flight => {
                            history.end();
                            apply_updates(
                                store,
                                conv,
                                session_id,
                                vec![AgentUpdate::Error(LOST_TURN.into()), AgentUpdate::Idle],
                                &mut cur_mode,
                                &mut acc,
                            );
                        }
                        _ => {}
                    }
                    if let Some(stray) = turn {
                        if let Ok((mut agent, _)) = crate::agent_shim::attach(&stray).await {
                            let _ = agent.shutdown(std::time::Duration::ZERO).await;
                        }
                    }
                    let _ = revive.replayed.send(());
                }
            }
            history
        }
        None => {
            if conv.has_saved(session_id) && !remembers(session_id, &config.extras.env) {
                super::say(conv, session_id, LOST_MEMORY.into());
            }
            let dormant = Dormant::create(&session.engine_record());
            History::new(session, dormant, conv.is_saved(session_id))
        }
    };

    loop {
        // A turn the previous engine was running: follow it to its end first.
        if let Some((turn, replayed)) = resumed_turn.take() {
            let attached = match crate::agent_shim::attach(&turn).await {
                Ok((agent, records)) => Some((agent, records, replayed)),
                Err(error) => {
                    tracing::warn!(session = %session_id, %error, "copilot: could not reattach the running turn");
                    let _ = replayed.send(());
                    None
                }
            };
            let outcome = match attached {
                Some(attached) => {
                    run_turn(
                        store,
                        conv,
                        config,
                        &[],
                        &expected_servers,
                        &mut cur_mode,
                        &mut acc,
                        &mut rx,
                        &mut drx,
                        &mut irx,
                        &mut mrx,
                        &mut model,
                        &mut effort,
                        &mut history,
                        Some(attached),
                    )
                    .await
                }
                None => Ok(Turn::default()),
            };
            finish_turn(
                store,
                conv,
                session_id,
                outcome,
                &mut queued,
                &mut cur_mode,
                &mut acc,
                &mut history,
            )
            .await;
            continue;
        }

        // Between turns: drain anything queued mid-turn first, else park on the
        // control channels.
        let (text, already_echoed) = match queued.pop_front() {
            Some(entry) => entry,
            None => tokio::select! {
                msg = rx.recv() => match msg {
                    Some(text) => (text, false),
                    None => break, // managed input dropped → session terminated
                },
                decision = drx.recv() => match decision {
                    Some(crate::session::ManagedDecision { approve, .. }) => { announce_decision(store, conv, session_id, approve, &mut cur_mode, &mut acc); continue }
                    None => break,
                },
                // Nothing is running between turns; an interrupt is a no-op rather
                // than an error (the user hit stop on an already-finished turn).
                intr = irx.recv() => match intr {
                    Some(()) => continue,
                    None => break,
                },
                switch = mrx.recv() => match switch {
                    Some(sw) => { apply_switch(store, conv, session_id, sw, &mut model, &mut effort, &mut cur_mode, &mut acc); continue }
                    None => break,
                },
            },
        };

        // Echo the user's message verbatim, but prepend the role instructions
        // (once) to what is actually sent to the agent.
        if !already_echoed {
            conv.push(session_id, vec![history.user(&text)]);
        }
        // The session was ended: nothing starts any more.
        if rx.is_closed() {
            queued.push_front((text, true));
            break;
        }
        let yolo = yolo_live.load(Ordering::Relaxed);
        // From this turn on the role brief has gone out (or there is none).
        history.start(&text, &model, &effort, yolo, true);
        let instructions = pending_instructions.take();
        let prompt = match &instructions {
            Some(instr) => format!("{instr}\n\n{text}"),
            None => text.clone(),
        };
        note_user_send(store, session_id, &mut cur_mode);

        let argv = turn_argv(&TurnArgs {
            prompt: &prompt,
            session_id,
            model: model.as_deref(),
            effort: effort.as_deref(),
            yolo,
            mcp_config: mcp_path.as_deref(),
            mcp_servers: &expected_servers,
            extra_args: &config.extras.extra_args,
        });

        let turn = run_turn(
            store,
            conv,
            config,
            &argv,
            &expected_servers,
            &mut cur_mode,
            &mut acc,
            &mut rx,
            &mut drx,
            &mut irx,
            &mut mrx,
            &mut model,
            &mut effort,
            &mut history,
            None,
        )
        .await;
        if turn.is_err() && instructions.is_some() {
            // It never ran: the role goes with the next.
            pending_instructions = instructions;
            history.not_briefed();
        }
        if turn.as_ref().is_ok_and(|turn| turn.unheard) {
            queued.push_front((text, true));
        }
        finish_turn(
            store,
            conv,
            session_id,
            turn,
            &mut queued,
            &mut cur_mode,
            &mut acc,
            &mut history,
        )
        .await;
    }

    for text in super::left_in(&mut rx) {
        conv.push(session_id, vec![history.user(&text)]);
        queued.push_back((text, true));
    }
    if let Some(notice) = super::stopped_before("Copilot", queued.len()) {
        super::say(conv, session_id, notice);
        super::save_chat(conv, session_id).await;
    }
    history.release();
    if let Some(path) = &mcp_path {
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}

/// What the chat says of a turn whose end nobody can tell any more.
const LOST_TURN: &str = "Workspacer stopped while Copilot worked on this message, and the rest of \
     its answer is lost. Send the message again if you still need it.";

/// What the chat says of a message that `-p` cannot carry.
const TOO_LONG: &str = "This message is too long for Copilot, and was not sent. Send it in parts, \
     or put the text into a file in the project and name that file.";

/// Whether the process could not start because of how long its arguments are.
fn is_too_long(error: &anyhow::Error) -> bool {
    /// What Windows calls a command line that is too long.
    const ERROR_FILENAME_EXCED_RANGE: i32 = 206;
    let of_system = |error: &std::io::Error| {
        error.kind() == std::io::ErrorKind::ArgumentListTooLong
            || cfg!(windows) && error.raw_os_error() == Some(ERROR_FILENAME_EXCED_RANGE)
    };
    let mut causes = error.chain().filter_map(|cause| cause.downcast_ref());
    causes.any(of_system)
}

/// One turn that is over.
#[derive(Default)]
struct Turn {
    report: TurnReport,
    /// Messages that arrived while it ran, to be sent next.
    mid_turn: Vec<String>,
    /// Its process, whose shim keeps the journal until it is let go of.
    agent: Option<AgentProcess>,
    /// An earlier engine started it, and may have seen its end.
    picked_up: bool,
    /// The session was ended before Copilot said a word: it did not get to
    /// the turn's message.
    unheard: bool,
}

/// Close out one turn: queue what arrived mid-turn, judge the outcome.
#[allow(clippy::too_many_arguments)]
async fn finish_turn(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    turn: anyhow::Result<Turn>,
    queued: &mut VecDeque<(String, bool)>,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    history: &mut History,
) {
    match turn {
        Ok(turn) => {
            queued.extend(turn.mid_turn.into_iter().map(|text| (text, true)));
            let mut outcome = turn_outcome(&turn.report);
            if turn.picked_up {
                outcome.retain(|update| {
                    !matches!(update, AgentUpdate::Error(why) if conv.ends_in_error(session_id, why))
                });
            }
            if turn.report.result_exit_code.is_none()
                && turn.agent.as_ref().is_some_and(AgentProcess::is_gone)
            {
                outcome = super::cut_off(conv, session_id).into_iter().collect();
                outcome.push(AgentUpdate::Idle);
            }
            apply_updates(store, conv, session_id, outcome, cur_mode, acc);
            super::save_chat(conv, session_id).await;
            // Before the journal goes: a turn that is over with its journal
            // there is dropped, one that is not without it is lost.
            history.end();
            if let Some(mut agent) = turn.agent {
                let _ = agent.shutdown(TURN_STOP_GRACE).await;
            }
        }
        Err(err) => {
            // Couldn't even start the process (missing binary, bad cwd).
            // That is a hard failure of the turn, never an Idle on its own.
            let why = if is_too_long(&err) {
                TOO_LONG.into()
            } else {
                format!("{err:#}")
            };
            apply_updates(
                store,
                conv,
                session_id,
                vec![AgentUpdate::Error(why), AgentUpdate::Idle],
                cur_mode,
                acc,
            );
            history.end();
        }
    }
}

/// How long a stopped turn's process gets before its group is killed; `-p`
/// has nothing to flush that the next turn needs.
const TURN_STOP_GRACE: std::time::Duration = std::time::Duration::ZERO;

/// Run one `copilot -p` process to completion, pumping its stdout JSONL through
/// [`translate`] + `apply_updates` and collecting everything [`turn_outcome`]
/// needs to judge it.
///
/// Returns the turn's report plus any user messages that arrived while it was
/// running — `-p` has no way to inject mid-turn, so they become the next turn's
/// prompts (already echoed into the conversation here so the user sees their
/// message land immediately).
///
/// `attached`: a turn a previous engine started, reconnected under its shim;
/// its journal is replayed before the turn is followed live.
#[allow(clippy::too_many_arguments)]
async fn run_turn(
    store: &SessionStore,
    conv: &ConversationStore,
    config: &SpawnConfig,
    argv: &[String],
    expected_servers: &[String],
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    rx: &mut mpsc::UnboundedReceiver<String>,
    drx: &mut mpsc::UnboundedReceiver<crate::session::ManagedDecision>,
    irx: &mut mpsc::UnboundedReceiver<()>,
    mrx: &mut mpsc::UnboundedReceiver<ModelSwitch>,
    model: &mut Option<String>,
    effort: &mut Option<String>,
    history: &mut History,
    attached: Option<(AgentProcess, Vec<Record>, tokio::sync::oneshot::Sender<()>)>,
) -> anyhow::Result<Turn> {
    let session_id = config.session_id.as_str();
    let picked_up = attached.is_some();
    let (mut agent, replay) = match attached {
        Some((agent, records, replayed)) => (agent, Some((records, replayed))),
        None => {
            let mut command = Command::new(&config.bin);
            command
                .args(argv)
                // Every TURN is its own process for this provider, so the profile's
                // COPILOT_HOME / token must be re-applied here rather than once at
                // session start — a session-scoped env would be right for a long-lived
                // child and silently wrong for this one. Merged, never replacing.
                .envs(&config.extras.env)
                .current_dir(&config.cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .scrub_host_authority()
                .no_console_window();
            // Under a shim when shims are on, so a turn outlives an engine
            // restart; the session itself is the dormant record.
            let record = EngineRecord {
                session_id: config.session_id.clone(),
                provider: "copilot".into(),
                transport: "turn".into(),
                config: Value::Null,
            };
            let agent = AgentProcess::spawn(&mut command, Some(&record))
                .await
                .with_context(|| format!("spawning `{} -p`", config.bin))?;
            history.runs();
            (agent, None)
        }
    };
    // Every turn is a process of its own, and a source of its own.
    let said = conv.from_source(session_id, &agent.life());
    let mut children = Children::new(conv, session_id, agent.life());
    let io = agent.take_io().context("copilot pipes")?;
    // `-p` reads nothing: its stdin closes at once (a shim's stdin is a pipe).
    drop(io.stdin);
    let mut stdout = BufReader::new(io.stdout).lines();
    let stderr_source: Box<dyn tokio::io::AsyncRead + Send + Unpin> = match io.stderr {
        Some(stderr) => stderr,
        None => Box::new(tokio::io::empty()),
    };
    let mut stderr = BufReader::new(stderr_source).lines();

    let mut report = TurnReport::default();
    let mut stderr_lines: Vec<String> = Vec::new();
    // Text already emitted per assistant message id, so a delta-less message
    // can be reconciled without double-rendering (see `message_tail`).
    let mut text = TextReconciler::default();

    if let Some((records, replayed)) = replay {
        let stderr_bytes: Vec<u8> = records
            .iter()
            .filter(|record| record.stream == Stream::Stderr)
            .flat_map(|record| record.data.iter().copied())
            .collect();
        stderr_lines.extend(
            String::from_utf8_lossy(&stderr_bytes)
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned),
        );
        for (stream, line) in crate::agent_shim::journal_lines(records) {
            if stream != Stream::Stdout {
                continue;
            }
            said.begin(Step::Said);
            if let Ok(event) = serde_json::from_slice::<Value>(&line) {
                said.happened_at(time_of(&event));
                history.event(&event);
                handle_event(
                    store,
                    &said,
                    session_id,
                    &event,
                    expected_servers,
                    &config.extras.env,
                    cur_mode,
                    acc,
                    &mut report,
                    &mut text,
                );
                children.hear(&event).await;
            }
            said.end();
        }
        said.caught_up();
        children.caught_up();
        tracing::info!(session = %session_id, "copilot: reattached to the running turn");
        let _ = replayed.send(());
    }

    // User messages that arrived while this turn was running; sent as the next
    // turn's prompt. `-p` has no way to inject mid-turn.
    let mut queued: Vec<String> = Vec::new();
    // Once stderr hits EOF, `next_line()` resolves instantly forever; without
    // this guard the select would spin at 100% CPU for the rest of the turn.
    let mut stderr_done = false;
    let mut stopped = false;
    let mut ended = false;
    let mut heard = picked_up;

    let mut turns = super::yielding::Yielding::new();
    loop {
        turns.let_others().await;
        tokio::select! {
            line = stdout.next_line() => match line {
                Ok(Some(line)) => {
                    said.begin(Step::Said);
                    if let Ok(event) = serde_json::from_str::<Value>(&line) {
                        heard = true;
                        said.happened_at(time_of(&event));
                        history.event(&event);
                        handle_event(
                            store, &said, session_id, &event, expected_servers,
                            &config.extras.env, cur_mode, acc, &mut report, &mut text,
                        );
                        children.hear(&event).await;
                    }
                    said.end();
                }
                // stdout EOF (or a read failure): the process is ending.
                Ok(None) => break,
                Err(err) => {
                    tracing::warn!(?err, session = %session_id, "copilot stdout read failed");
                    break;
                }
            },
            line = stderr.next_line(), if !stderr_done => match line {
                Ok(Some(line)) => {
                    let line = line.trim();
                    if !line.is_empty() { stderr_lines.push(line.to_string()) }
                }
                // EOF or a read error: stop polling this branch (see stderr_done).
                _ => stderr_done = true,
            },
            msg = rx.recv() => match msg {
                Some(text) => {
                    // Echo immediately so the user sees their message land, but
                    // hold the text for the next turn.
                    conv.push(session_id, vec![history.user(&text)]);
                    queued.push(text);
                }
                None => {
                    // Session terminated mid-turn: kill the child and stop.
                    ended = true;
                    report.interrupted = true;
                    stopped = true;
                    break;
                }
            },
            decision = drx.recv() => {
                if let Some(approve) = decision.map(|d| d.approve) {
                    announce_decision(store, conv, session_id, approve, cur_mode, acc);
                    if !approve {
                        // "No" is the only decision with anything to act on: stop
                        // the turn, since nothing is parked waiting for a "yes".
                        report.interrupted = true;
                        stopped = true;
                        break;
                    }
                }
            }
            intr = irx.recv() => {
                if intr.is_some() {
                    report.interrupted = true;
                    stopped = true;
                    break;
                }
            }
            switch = mrx.recv() => {
                if let Some(sw) = switch {
                    // Applied to the NEXT turn's argv — this turn's process was
                    // already launched with the previous selection.
                    apply_switch(store, conv, session_id, sw, model, effort, cur_mode, acc);
                }
            }
        }
    }

    if stopped {
        super::save_chat(conv, session_id).await;
        let _ = agent.shutdown(TURN_STOP_GRACE).await;
    } else {
        agent.exited().await;
    }
    // Drain whatever stderr is still buffered before judging the turn — the
    // whole failure shape this guards against writes its prose there.
    if !stderr_done {
        while let Ok(Some(line)) = stderr.next_line().await {
            let line = line.trim();
            if !line.is_empty() {
                stderr_lines.push(line.to_string());
            }
        }
    }
    // Reaps the process, which tells its exit code; a shim knows it already.
    if !agent.is_shim() {
        let _ = agent.shutdown(TURN_STOP_GRACE).await;
    }
    report.stderr = stderr_lines.join("\n");
    report.process_exit_code = agent.exit_code();
    Ok(Turn {
        report,
        mid_turn: queued,
        agent: Some(agent).filter(AgentProcess::is_shim),
        picked_up,
        unheard: ended && !heard,
    })
}

/// Apply one stdout event: translate it, plus the two things translation can't
/// see (the per-message text tally, and whether our MCP servers attached).
#[allow(clippy::too_many_arguments)]
fn handle_event(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    event: &Value,
    expected_servers: &[String],
    env: &HashMap<String, String>,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    report: &mut TurnReport,
    text: &mut TextReconciler,
) {
    let ty = event.get("type").and_then(Value::as_str).unwrap_or("");
    let data = event.get("data").cloned().unwrap_or(Value::Null);
    let mut updates = translate(event);

    // Reconcile a message whose deltas didn't cover it (non-streaming path).
    if let Some(tail) = text.observe(event) {
        updates.extend(message_id(&data));
        updates.push(AgentUpdate::AssistantText(tail));
    }

    match ty {
        // The dynamic capability cliff: an org policy can disable third-party
        // MCP servers, in which case Copilot reports `servers: []` and carries
        // on. Say so loudly — a facade-less supervisor must not pass for a
        // working one.
        "session.mcp_servers_loaded" | "session.mcp_server_status_changed" => {
            let mut missing = if ty == "session.mcp_servers_loaded" {
                missing_mcp_servers(expected_servers, &data)
            } else {
                failed_mcp_server(expected_servers, &data)
                    .into_iter()
                    .collect()
            };
            missing.retain(|name| !report.missing_servers.contains(name));
            report.missing_servers.extend(missing.iter().cloned());
            let (failed, blocked): (Vec<_>, Vec<_>) = missing
                .into_iter()
                .partition(|name| could_not_connect(name, &data));
            for (names, failed) in [(failed, true), (blocked, false)] {
                let text = missing_servers_text(&names, failed);
                // Every message is a process that connects anew: once is
                // enough for the chat.
                if !names.is_empty() && !says(conv, session_id, &text) {
                    updates.push(AgentUpdate::SideError(text));
                }
            }
        }
        // The plan changed. The event says only that (`data` is empty — see
        // [`translate`]), so the todos themselves are read out of the session's
        // own db. Skipped when translation already produced a Plan, so a future
        // CLI that starts carrying the list on the wire wins over the file.
        "session.todos_changed" if !updates.iter().any(|u| matches!(u, AgentUpdate::Plan(_))) => {
            if let Some(plan) = session_todos(session_id, env) {
                updates.push(AgentUpdate::Plan(plan));
            }
        }
        // The terminal event: the only place an exit code for the TURN appears.
        //
        // Also the plan's backstop. `session.todos_changed` is `ephemeral`, and
        // an ephemeral event is exactly the kind a process teardown can race, so
        // the last read is taken here where the turn is definitively over. The
        // plan is a last-write-wins full replacement, so a redundant re-read is
        // free and a missed one would leave the card a turn stale forever.
        "result" => {
            report.result_exit_code = event.get("exitCode").and_then(Value::as_i64);
            if let Some(plan) = session_todos(session_id, env) {
                updates.push(AgentUpdate::Plan(plan));
            }
        }
        _ => {}
    }

    if updates.iter().any(|u| {
        matches!(
            u,
            AgentUpdate::AssistantText(_) | AgentUpdate::ToolUse { .. }
        )
    }) {
        report.produced_output = true;
    }
    if !updates.is_empty() {
        apply_updates(store, conv, session_id, updates, cur_mode, acc);
    }
}

/// Answer an approval decision loudly.
///
/// Copilot's `-p` mode never parks an approval card — it cannot ask (see the
/// module doc), so this channel exists for two reasons: so the daemon's
/// `/approve` route doesn't fail closed on a copilot session, and so a "no"
/// still does the one thing it can meaningfully do, which is stop the turn (the
/// caller handles that part). Either way the user is TOLD, rather than having
/// their decision silently swallowed.
fn announce_decision(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    approve: bool,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
) {
    let note = if approve {
        "Copilot's non-interactive mode has no approval gate — tools already ran, so there was \
         nothing to approve."
    } else {
        "Copilot's non-interactive mode has no approval gate, so a denial can't block a specific \
         tool — stopping the turn instead."
    };
    apply_updates(
        store,
        conv,
        session_id,
        vec![AgentUpdate::SideError(note.to_string())],
        cur_mode,
        acc,
    );
}

/// Apply a live model/effort switch. Both take effect on the NEXT turn, because
/// the next turn is a whole new process — which is why copilot can advertise
/// them as live at all.
#[allow(clippy::too_many_arguments)]
fn apply_switch(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    sw: ModelSwitch,
    model: &mut Option<String>,
    effort: &mut Option<String>,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
) {
    if let Some(e) = sw.effort {
        *effort = Some(e.clone());
        apply_updates(
            store,
            conv,
            session_id,
            vec![AgentUpdate::Effort(e)],
            cur_mode,
            acc,
        );
    }
    if let Some(m) = sw.model {
        // Reflect it on the status line now so the pill doesn't wait for the
        // next turn's usage event.
        apply_updates(
            store,
            conv,
            session_id,
            vec![AgentUpdate::Usage {
                model: Some(m.clone()),
                input_tokens: None,
                output_tokens: None,
                cached_input_tokens: None,
                cost_usd: None,
                context_tokens: None,
                context_window: None,
            }],
            cur_mode,
            acc,
        );
        *model = Some(m);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// An engine with the chats in `chats` takes in the history `file` of the
    /// session `s`. The chat it then has, and what is still to be sent.
    fn revive(chats: &std::path::Path, file: &std::path::Path) -> (Value, Vec<String>) {
        let (store, conv) = (SessionStore::new(), ConversationStore::new());
        let state = crate::store::Db::open(chats.with_extension("state")).unwrap();
        conv.save_chats_in(chats, &state);
        conv.open_chat("s", "copilot", None, conv.load_chat("s"));
        store.register_managed("s", "/tmp", "copilot");
        let mut mode = SessionMode::Input;
        let mut acc = UsageAcc::new();
        let replayed = replay_history(
            file,
            &store,
            &conv,
            "s",
            &[],
            &HashMap::new(),
            &mut mode,
            &mut acc,
            false,
        );
        assert!(conv.flush_chats(std::time::Duration::from_secs(20)));
        (
            serde_json::to_value(conv.snapshot("s").unwrap().1).unwrap(),
            replayed.queued.into(),
        )
    }

    fn history(lines: &[Value]) -> std::path::PathBuf {
        let path = crate::testtmp::db_path("history");
        let lines: Vec<String> = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(&path, lines.concat()).unwrap();
        path
    }

    fn turn(at: &str) -> Vec<Value> {
        let event = |kind: &str, data: Value| json!({ "e": { "type": kind, "timestamp": at, "data": data } });
        vec![
            json!({ "s": "look" }),
            event(
                "assistant.message_delta",
                json!({ "messageId": "m1", "deltaContent": "One. " }),
            ),
            event(
                "assistant.message",
                json!({ "messageId": "m1", "content": "One. " }),
            ),
            event(
                "assistant.message",
                json!({ "messageId": "m2", "content": "Two." }),
            ),
            json!({ "x": true }),
        ]
    }

    #[test]
    fn a_session_of_an_engine_without_saved_chats_brings_its_history_once() {
        let mut lines = vec![json!({ "u": "look" })];
        lines.extend(turn("2026-12-31T10:00:00.000Z"));
        lines.push(json!({ "u": "and then" }));
        let file = history(&lines);
        let chats = crate::testtmp::db_path("chats");
        let (chat, queued) = revive(&chats, &file);
        let texts: Vec<&str> = chat
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["text"].as_str().unwrap())
            .collect();
        assert_eq!(texts, ["look", "One. ", "Two.", "and then"]);
        assert_eq!(chat[1]["timestamp"], "2026-12-31T10:00:00.000Z");
        assert_eq!(queued, ["and then"]);
        assert_eq!(revive(&chats, &file).0, chat);
    }

    #[test]
    fn a_failed_connection_is_told_once_in_a_chat_and_blames_no_policy() {
        let (store, conv) = (SessionStore::new(), ConversationStore::new());
        store.register_managed("s", "/tmp", "copilot");
        let failed = json!({ "type": "session.mcp_servers_loaded", "data": { "servers": [
            { "name": "workspacer", "status": "failed", "error": "transport failure" }
        ] } });
        // Three turns, a process each.
        for _ in 0..3 {
            handle_event(
                &store,
                &conv,
                "s",
                &failed,
                &["workspacer".to_owned()],
                &HashMap::new(),
                &mut SessionMode::Responding,
                &mut UsageAcc::new(),
                &mut TurnReport::default(),
                &mut TextReconciler::default(),
            );
        }
        let chat = serde_json::to_string(&conv.snapshot("s").unwrap().1).unwrap();
        assert_eq!(
            chat.matches("Error: Copilot could not connect to").count(),
            1,
            "{chat}"
        );
        assert!(!chat.contains("policy"), "{chat}");
        // It works without them: no turn failed.
        assert!(chat.contains(r#""scope":"session""#), "{chat}");
        assert_eq!(store.turn_fault("s"), None);
    }

    #[test]
    fn only_a_turn_whose_process_was_never_seen_is_one_that_never_ran() {
        let replay = |lines: &[Value]| {
            let (store, conv) = (SessionStore::new(), ConversationStore::new());
            store.register_managed("s", "/tmp", "copilot");
            let (mut mode, mut acc) = (SessionMode::Input, UsageAcc::new());
            let file = history(lines);
            replay_history(
                &file,
                &store,
                &conv,
                "s",
                &[],
                &HashMap::new(),
                &mut mode,
                &mut acc,
                false,
            )
        };
        let now = crate::session::prompt_cache::now_ms();
        let begin = |at: i64| json!({ "s": "look", "r": false, "at": at });
        let sent = json!({ "u": "look" });
        assert_eq!(
            replay(&[sent.clone(), begin(now)]).unseen.as_deref(),
            Some("look")
        );
        // It ran; an engine that kept no account of that wrote the line; a
        // shim would have given up waiting by now.
        for lines in [
            [begin(now), json!({ "r": true })],
            [sent.clone(), json!({ "s": "look" })],
            [sent.clone(), begin(now - 86_400_000)],
        ] {
            let replayed = replay(&lines);
            assert!(replayed.in_flight);
            assert_eq!(replayed.unseen, None, "{lines:?}");
        }
        // Put back, it waits before what was sent after it.
        let later = json!({ "u": "and then" });
        let replayed = replay(&[sent, later, begin(now), json!({ "n": true })]);
        assert!(!replayed.in_flight);
        assert_eq!(replayed.queued, ["look", "and then"]);
    }

    #[test]
    fn the_turns_of_an_older_engine_run_in_between_are_put_in_the_chat_once() {
        let said = |text: &str, id: &str, at: &str| json!({ "u": text, "id": id, "at": at });
        let mut lines = vec![said("look", "u1", "2026-12-31T09:59:59Z")];
        lines.extend(turn("2026-12-31T10:00:00.000Z"));
        let chats = crate::testtmp::db_path("chats");
        let (before, ..) = revive(&chats, &history(&lines));

        // As the older engine writes them: messages without an id or a time.
        for (text, at) in [("again", "11"), ("once more", "12")] {
            lines.push(json!({ "u": text }));
            lines.extend(turn(&format!("2026-12-31T{at}:00:00.000Z")));
        }
        // Of a turn of this engine only what the chat does not say is there.
        lines.push(said("later", "u4", "2026-12-31T10:30:00Z"));
        lines.push(json!({ "s": "later" }));
        lines.push(
            json!({ "e": { "type": "result", "timestamp": "2026-12-31T13:00:00Z",
                                  "exitCode": 0 } }),
        );
        lines.push(json!({ "x": true }));
        lines.push(json!({ "u": "and then" }));
        let file = history(&lines);
        for _ in 0..2 {
            let (chat, queued) = revive(&chats, &file);
            let chat = chat.as_array().unwrap();
            assert_eq!(chat[..3], before.as_array().unwrap()[..]);
            let texts: Vec<&str> = chat[3..]
                .iter()
                .map(|item| item["text"].as_str().unwrap())
                .collect();
            let turns = ["again", "One. ", "Two.", "once more", "One. ", "Two."];
            assert_eq!(texts, [&turns[..], &["and then"]].concat());
            assert_eq!(chat[4]["timestamp"], "2026-12-31T11:00:00.000Z");
            assert_eq!(queued, ["and then"]);
        }
    }

    #[test]
    fn only_what_the_chat_does_not_say_is_kept_beside_a_saved_chat() {
        let capture = include_str!("testdata/copilot-wire-capture.jsonl");
        let events = capture
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap());
        let kept: std::collections::BTreeSet<String> = events
            .filter(is_more_than_chat)
            .map(|event| event["type"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            Vec::from_iter(kept),
            ["model.model_call_success", "model.turn_started", "result"]
        );
        assert!(is_more_than_chat(
            &json!({ "type": "session.todos_changed" })
        ));
    }

    #[test]
    fn a_message_the_engine_died_with_is_put_in_the_chat_once() {
        let said = |text: &str, id: &str, at: &str| json!({ "u": text, "id": id, "at": at });
        let first = said("look", "u1", "2026-12-31T09:59:59Z");
        let mut lines = vec![first];
        lines.extend(turn("2026-12-31T10:00:00.000Z"));
        let chats = crate::testtmp::db_path("chats");
        let (before, ..) = revive(&chats, &history(&lines));

        // One that is not in what the engine holds of a long chat, and one
        // that nobody saved.
        lines.insert(0, said("long ago", "u0", "2026-12-31T08:00:00Z"));
        lines.push(said("and then", "u2", "2026-12-31T10:00:05Z"));
        let file = history(&lines);
        for _ in 0..2 {
            let (chat, queued) = revive(&chats, &file);
            let chat = chat.as_array().unwrap();
            assert_eq!(chat[..3], before.as_array().unwrap()[..]);
            assert_eq!(chat.len(), 4);
            assert_eq!(chat[3]["text"], "and then");
            assert_eq!(chat[3]["message_id"], "u2");
            assert_eq!(queued.last().unwrap(), "and then");
        }
    }

    // Every fixture below is a verbatim line (or a faithful trim of one) from
    // .workspacer/reports/2026-08-28-copilot-wire-capture.jsonl — a real
    // `copilot -p --output-format json` capture taken against v1.0.81 on
    // 2026-08-28, not a docs-derived guess.

    /// The whole capture, replayed through the real translation + text
    /// reconciliation exactly as `handle_event` drives them.
    ///
    /// `testdata/copilot-wire-capture.jsonl` is two real `copilot -p
    /// --output-format json` runs against v1.0.81 on 2026-08-28 (one calling an
    /// MCP tool through a registered third-party server, one creating a file and
    /// running a shell command). Lines are verbatim except that opaque blobs the
    /// adapter never reads — encrypted reasoning, api ids, the full tool-schema
    /// and message-history dumps — were removed to keep the fixture reviewable;
    /// the full untrimmed capture lives at
    /// `.workspacer/reports/2026-08-28-copilot-wire-capture.jsonl`.
    fn replay_capture() -> (Vec<AgentUpdate>, Vec<Value>) {
        const CAPTURE: &str = include_str!("testdata/copilot-wire-capture.jsonl");
        let mut text = TextReconciler::default();
        let mut updates = Vec::new();
        let mut events = Vec::new();
        for line in CAPTURE.lines().filter(|l| !l.trim().is_empty()) {
            let event: Value = serde_json::from_str(line).expect("fixture line is JSON");
            updates.extend(translate(&event));
            if let Some(tail) = text.observe(&event) {
                updates.push(AgentUpdate::AssistantText(tail));
            }
            events.push(event);
        }
        (updates, events)
    }

    #[test]
    fn the_capture_reconstructs_every_assistant_message_exactly_once() {
        let (updates, events) = replay_capture();
        // What the CLI said the complete messages were.
        let expected: Vec<String> = events
            .iter()
            .filter(|e| e["type"] == "assistant.message")
            .filter_map(|e| e.pointer("/data/content").and_then(Value::as_str))
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        // Two of the five assistant messages in the capture are tool-call
        // messages with empty content; the other two carry the real replies.
        assert_eq!(expected.len(), 2, "the capture has two non-empty replies");

        // What we would have rendered: concatenated assistant text, split at
        // the turn boundaries the whole-message events mark.
        let rendered: String = updates
            .iter()
            .filter_map(|u| match u {
                AgentUpdate::AssistantText(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        let joined: String = expected.concat();
        assert_eq!(
            rendered, joined,
            "assistant text must reconstruct the CLI's own messages exactly — no \
             duplication from taking both the deltas and the whole message, and \
             nothing dropped"
        );
    }

    #[test]
    fn the_capture_pairs_every_tool_call_with_its_result() {
        let (updates, _) = replay_capture();
        let calls: Vec<&str> = updates
            .iter()
            .filter_map(|u| match u {
                AgentUpdate::ToolUse { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        let results: Vec<&str> = updates
            .iter()
            .filter_map(|u| match u {
                AgentUpdate::ToolResult { tool_use_id, .. } => Some(tool_use_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(calls.len(), 3, "capture has three tool calls");
        assert_eq!(
            calls, results,
            "every ToolUse must be joined to a ToolResult by the same id, in order — \
             that pairing is what renders a call and its output as one card"
        );
        // No result in this capture failed, so nothing may be painted red.
        assert!(updates
            .iter()
            .all(|u| !matches!(u, AgentUpdate::ToolResult { is_error: true, .. })));
    }

    #[test]
    fn the_capture_never_yields_an_idle_or_an_error() {
        // Both runs in the fixture succeeded (exit 0, empty stderr, a `result`
        // event). If translation invented an `Idle` here the driver's
        // verdict would be bypassed entirely; if it invented an `Error`, two
        // clean turns would render as failures.
        let (updates, _) = replay_capture();
        assert!(!updates.contains(&AgentUpdate::Idle));
        assert!(!updates.iter().any(|u| matches!(u, AgentUpdate::Error(_))));
        // And the healthy shape does close out as a plain Idle.
        assert_eq!(turn_outcome(&good()), vec![AgentUpdate::Idle]);
    }

    #[test]
    fn the_capture_reports_real_tokens_and_a_context_window() {
        let (updates, _) = replay_capture();
        let usages: Vec<_> = updates
            .iter()
            .filter_map(|u| match u {
                AgentUpdate::Usage {
                    model,
                    input_tokens,
                    output_tokens,
                    context_tokens,
                    context_window,
                    ..
                } => Some((
                    model.clone(),
                    *input_tokens,
                    *output_tokens,
                    *context_tokens,
                    *context_window,
                )),
                _ => None,
            })
            .collect();
        assert!(
            !usages.is_empty(),
            "the capture carries model.* usage events"
        );
        // Copilot's own window for the model it used — not the table's guess.
        assert!(
            usages.iter().any(|(_, _, _, _, w)| *w == Some(144_000)),
            "model.turn_started must surface Copilot's max_context_window_tokens"
        );
        // Real per-call token counts, and every one names its model.
        assert!(usages
            .iter()
            .any(|(_, i, o, _, _)| i.is_some_and(|v| v > 0) && o.is_some_and(|v| v > 0)));
        assert!(usages.iter().all(|(m, _, _, _, _)| m.is_some()));
        assert!(
            usages
                .iter()
                .filter(|(_, input, _, _, _)| input.is_some())
                .all(|(_, input, _, context, _)| context == input),
            "Copilot health must use per-call prompt input, never total_tokens"
        );
        // Cost is never claimed from the wire: Copilot bills AI credits.
        assert!(updates.iter().all(|u| !matches!(
            u,
            AgentUpdate::Usage {
                cost_usd: Some(_),
                ..
            }
        )));
    }

    #[test]
    fn copilot_health_correlates_runtime_window_and_excludes_output_reasoning() {
        let (_, events) = replay_capture();
        let start = events
            .iter()
            .find(|event| event["type"] == "model.turn_started")
            .expect("captured turn start");
        let success = events
            .iter()
            .find(|event| event["type"] == "model.model_call_success")
            .expect("captured model success");

        let store = SessionStore::new();
        store.register_managed("copilot-health", "/tmp", "copilot");
        let conv = ConversationStore::new();
        let mut mode = SessionMode::Input;
        let mut acc = UsageAcc::new();
        acc.additive();
        acc.correlate_runtime_window_by_model();

        apply_updates(
            &store,
            &conv,
            "copilot-health",
            translate(start),
            &mut mode,
            &mut acc,
        );
        assert!(store
            .get("copilot-health")
            .unwrap()
            .status_line
            .unwrap()
            .context_health
            .is_none());

        apply_updates(
            &store,
            &conv,
            "copilot-health",
            translate(success),
            &mut mode,
            &mut acc,
        );
        let health = store
            .get("copilot-health")
            .unwrap()
            .status_line
            .unwrap()
            .context_health
            .expect("same-model runtime window + prompt pair");
        assert_eq!(health.used_tokens, 17_563);
        assert_eq!(health.window_tokens, 144_000);
        assert_ne!(health.used_tokens, 17_741, "total_tokens includes output");
        assert_eq!(health.provider, "copilot");

        let mut mismatch = success.clone();
        mismatch["data"]["modelCall"]["model"] = Value::String("different-model".into());
        apply_updates(
            &store,
            &conv,
            "copilot-health",
            translate(&mismatch),
            &mut mode,
            &mut acc,
        );
        assert!(
            store
                .get("copilot-health")
                .unwrap()
                .status_line
                .unwrap()
                .context_health
                .is_none(),
            "a prompt may not borrow another model's runtime window"
        );
    }

    #[test]
    fn copilot_split_health_requires_both_explicit_model_identities() {
        let (_, events) = replay_capture();
        let start = events
            .iter()
            .find(|event| event["type"] == "model.turn_started")
            .expect("captured turn start")
            .clone();
        let success = events
            .iter()
            .find(|event| event["type"] == "model.model_call_success")
            .expect("captured model success")
            .clone();

        let run = |first: Value, second: Value| {
            let store = SessionStore::new();
            store.register_managed("copilot-identities", "/tmp", "copilot");
            let conv = ConversationStore::new();
            let mut mode = SessionMode::Input;
            let mut acc = UsageAcc::new();
            acc.additive();
            acc.correlate_runtime_window_by_model();
            apply_updates(
                &store,
                &conv,
                "copilot-identities",
                translate(&first),
                &mut mode,
                &mut acc,
            );
            apply_updates(
                &store,
                &conv,
                "copilot-identities",
                translate(&second),
                &mut mode,
                &mut acc,
            );
            store
                .get("copilot-identities")
                .unwrap()
                .status_line
                .unwrap()
        };

        let mut ownerless_window = start.clone();
        ownerless_window["data"]
            .as_object_mut()
            .unwrap()
            .remove("model");
        assert!(
            run(ownerless_window, success.clone())
                .context_health
                .is_none(),
            "a named usage event may not borrow a window whose event had no model identity"
        );

        let mut ownerless_usage = success;
        ownerless_usage["data"]["modelCall"]
            .as_object_mut()
            .unwrap()
            .remove("model");
        ownerless_usage["data"]
            .as_object_mut()
            .unwrap()
            .remove("model");
        assert!(
            run(start, ownerless_usage).context_health.is_none(),
            "an unnamed usage event may not borrow a named window via the accumulator's prior model"
        );
    }

    #[test]
    fn the_captures_models_are_all_priceable() {
        // Copilot's catalog spans four vendors. A model the pricing table can't
        // match yields a blank cost readout, so the ids the CLI actually reports
        // have to resolve — see session::pricing's BUILTIN and its TS twin.
        let (updates, _) = replay_capture();
        for u in &updates {
            if let AgentUpdate::Usage {
                model: Some(model), ..
            } = u
            {
                assert!(
                    crate::session::pricing::rates_for(model).is_some(),
                    "no pricing row matches the model copilot reported: {model}"
                );
            }
        }
    }

    #[test]
    fn assistant_delta_is_busy_plus_text() {
        let ev = json!({
            "type": "assistant.message_delta",
            "data": { "messageId": "17717801", "deltaContent": "4" },
            "ephemeral": true
        });
        assert_eq!(
            translate(&ev),
            vec![
                AgentUpdate::Busy,
                AgentUpdate::Message("17717801".into()),
                AgentUpdate::AssistantText("4".into())
            ]
        );
    }

    #[test]
    fn whole_message_carries_no_text_of_its_own() {
        // Both the deltas and the whole message carry the same content; taking
        // text from both would render every assistant reply twice.
        let ev = json!({
            "type": "assistant.message",
            "data": { "messageId": "m1", "model": "gpt-5-mini", "content": "4", "toolRequests": [] }
        });
        assert_eq!(translate(&ev), vec![AgentUpdate::Busy]);
    }

    #[test]
    fn message_tail_reconciles_a_delta_less_message() {
        // Normal streaming path: deltas covered it.
        assert_eq!(message_tail("hello world", "hello world"), None);
        // Partially streamed (stream cut short).
        assert_eq!(message_tail("hello", "hello world"), Some(" world".into()));
        // No deltas at all (--stream off): the whole message is new.
        assert_eq!(message_tail("", "hello"), Some("hello".into()));
        // Nothing to say.
        assert_eq!(message_tail("", ""), None);
        // Divergent (shouldn't happen): prefer losing nothing over duplicating.
        assert_eq!(message_tail("abc", "xyz"), None);
    }

    #[test]
    fn tool_execution_start_is_a_tool_use() {
        let ev = json!({
            "type": "tool.execution_start",
            "data": {
                "toolCallId": "toolu_01KWtV",
                "toolName": "bash",
                "arguments": { "command": "wc -c probe.txt", "description": "Count bytes" },
                "turnId": "0",
                "model": "claude-haiku-4.5"
            }
        });
        assert_eq!(
            translate(&ev),
            vec![
                AgentUpdate::Busy,
                AgentUpdate::ToolUse {
                    id: "toolu_01KWtV".into(),
                    name: "bash".into(),
                    input: json!({ "command": "wc -c probe.txt", "description": "Count bytes" }),
                }
            ]
        );
    }

    #[test]
    fn mcp_tool_keeps_its_qualified_name() {
        // The facade's tools arrive as `<server>-<tool>`; the GUI's cards key on
        // that qualified id, so it must survive translation intact.
        let ev = json!({
            "type": "tool.execution_start",
            "data": {
                "toolCallId": "toolu_01TJ",
                "toolName": "wksprobe-wks_probe_ping",
                "arguments": {},
                "toolTitle": "wks_probe_ping",
                "mcpServerName": "wksprobe",
                "mcpToolName": "wks_probe_ping"
            }
        });
        match &translate(&ev)[1] {
            AgentUpdate::ToolUse { name, .. } => assert_eq!(name, "wksprobe-wks_probe_ping"),
            other => panic!("expected ToolUse, got {other:?}"),
        }
    }

    #[test]
    fn tool_result_success_and_failure() {
        let ok = json!({
            "type": "tool.execution_complete",
            "data": {
                "toolCallId": "toolu_01KWtV",
                "success": true,
                "result": { "content": "6 probe.txt\n<shellId: 0 completed with exit code 0>" }
            }
        });
        assert_eq!(
            translate(&ok),
            vec![AgentUpdate::ToolResult {
                tool_use_id: "toolu_01KWtV".into(),
                content: "6 probe.txt\n<shellId: 0 completed with exit code 0>".into(),
                is_error: false,
            }]
        );

        // The path-confinement refusal, verbatim from the capture. `-p` mode
        // cannot ask, so this is what a "denied" looks like — and it MUST be
        // marked as an error or the pane renders a refusal as a normal result.
        let denied = json!({
            "type": "tool.execution_complete",
            "data": {
                "toolCallId": "call_S9ph",
                "success": false,
                "error": {
                    "message": "Permission denied and could not request permission from user",
                    "code": "denied"
                }
            }
        });
        assert_eq!(
            translate(&denied),
            vec![AgentUpdate::ToolResult {
                tool_use_id: "call_S9ph".into(),
                content: "Permission denied and could not request permission from user (denied)"
                    .into(),
                is_error: true,
            }]
        );
    }

    #[test]
    fn model_call_success_yields_real_token_usage() {
        let ev = json!({
            "type": "model.model_call_success",
            "data": {
                "kind": "model_call_success",
                "turn": 0,
                "modelCall": { "model": "claude-haiku-4.5" },
                "responseChunk": {
                    "model": "claude-haiku-4-5-20251001",
                    "usage": {
                        "prompt_tokens": 17515,
                        "completion_tokens": 368,
                        "total_tokens": 17883,
                        "prompt_tokens_details": { "cached_tokens": 11560, "cache_creation_tokens": 5945 }
                    }
                }
            }
        });
        assert_eq!(
            translate(&ev),
            vec![AgentUpdate::Usage {
                model: Some("claude-haiku-4.5".into()),
                input_tokens: Some(17515),
                output_tokens: Some(368),
                cached_input_tokens: Some(11560),
                // AI credits are the only figure on the wire — never a dollar.
                cost_usd: None,
                // Active context is the call's prompt, not prompt + completion.
                context_tokens: Some(17515),
                context_window: None,
            }]
        );
    }

    #[test]
    fn turn_started_reports_copilots_own_context_window() {
        // 144000 is Copilot's window for claude-haiku-4.5 — not Anthropic's
        // 200k. A provider-reported window outranks the table, which is the
        // point of carrying it.
        let ev = json!({
            "type": "model.turn_started",
            "data": {
                "kind": "turn_started",
                "model": "claude-haiku-4.5",
                "modelInfo": {
                    "capabilities": { "limits": { "max_context_window_tokens": 144000 } }
                }
            }
        });
        assert_eq!(
            translate(&ev),
            vec![AgentUpdate::Usage {
                model: Some("claude-haiku-4.5".into()),
                input_tokens: None,
                output_tokens: None,
                cached_input_tokens: None,
                cost_usd: None,
                context_tokens: None,
                context_window: Some(144_000),
            }]
        );
    }

    #[test]
    fn policy_warning_is_an_error_not_a_log_line() {
        // The exact event the scout captured when the org policy blocked
        // third-party MCP servers. Everything else on that run looked healthy.
        let ev = json!({
            "type": "session.warning",
            "data": {
                "message": "Third-party MCP servers are disabled by your organization's Copilot policy. Only built-in servers are available.",
                "warningType": "policy"
            },
            "ephemeral": true
        });
        assert_eq!(
            translate(&ev),
            vec![AgentUpdate::SideError(
                "Third-party MCP servers are disabled by your organization's Copilot policy. Only built-in servers are available.".into()
            )]
        );
        // A non-policy warning is noise, not a session error.
        let noise = json!({
            "type": "session.warning",
            "data": { "message": "something minor", "warningType": "deprecation" }
        });
        assert!(translate(&noise).is_empty());
    }

    #[test]
    fn translate_never_emits_idle() {
        // THE trap (codex.rs:57-67, reached by a different road). `assistant.idle`
        // fires while the process is still alive and says nothing about whether
        // the turn succeeded — a bare Idle here would erase every failure whose
        // only evidence is stderr.
        for ty in [
            "assistant.idle",
            "assistant.turn_end",
            "model.turn_ended",
            "result",
            "session.usage_checkpoint",
        ] {
            let ev = json!({ "type": ty, "data": {} });
            assert!(
                !translate(&ev).contains(&AgentUpdate::Idle),
                "{ty} must not translate to a bare Idle"
            );
        }
    }

    #[test]
    fn unknown_and_malformed_events_are_ignored() {
        assert!(translate(&json!({})).is_empty());
        assert!(translate(&Value::Null).is_empty());
        assert!(
            translate(&json!({ "type": "session.background_tasks_changed", "data": {} }))
                .is_empty()
        );
        assert!(translate(&json!({ "type": "assistant.tool_call_delta" })).is_empty());
        assert!(
            translate(&json!({ "type": "model.captured_assignment_context", "data": {} }))
                .is_empty()
        );
    }

    // ── sub-agents (the second live capture) ───────────────────────────────

    /// The two-subagent run, replayed exactly as `handle_event` drives
    /// translation.
    ///
    /// `testdata/copilot-subagent-capture.jsonl` is one real `copilot -p
    /// --output-format json` run against v1.0.81 (2026-08-28) that dispatched
    /// two background `explore` agents in parallel. Verbatim except that long
    /// content strings were clipped and the 13 `session.background_tasks_changed`
    /// pings were cut to two (they are identical and empty — that IS the point
    /// of keeping any).
    fn replay_subagent_capture() -> (Vec<AgentUpdate>, Vec<Value>) {
        const CAPTURE: &str = include_str!("testdata/copilot-subagent-capture.jsonl");
        let mut text = TextReconciler::default();
        let mut updates = Vec::new();
        let mut events = Vec::new();
        for line in CAPTURE.lines().filter(|l| !l.trim().is_empty()) {
            let event: Value = serde_json::from_str(line).expect("fixture line is JSON");
            updates.extend(translate(&event));
            if let Some(tail) = text.observe(&event) {
                updates.push(AgentUpdate::AssistantText(tail));
            }
            events.push(event);
        }
        (updates, events)
    }

    fn subagent_updates(updates: &[AgentUpdate]) -> Vec<&SubagentUpdate> {
        updates
            .iter()
            .filter_map(|u| match u {
                AgentUpdate::Subagent(s) => Some(s),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_capture_opens_and_closes_a_row_for_each_subagent() {
        let (updates, _) = replay_subagent_capture();
        let subs = subagent_updates(&updates);
        let ids: std::collections::BTreeSet<&str> = subs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids.len(), 2, "the run dispatched two agents");

        for id in ids {
            let mine: Vec<&&SubagentUpdate> = subs.iter().filter(|s| s.id == id).collect();
            let opened = mine
                .iter()
                .find(|s| s.status == SubagentStatus::Running)
                .expect("row opens");
            assert_eq!(opened.agent_type.as_deref(), Some("explore"));
            assert!(
                opened
                    .tool_use_id
                    .as_deref()
                    .is_some_and(|t| t.starts_with("toolu_")),
                "the row must carry the `task` call id that spawned it, so the GUI \
                 can nest it under its own tool card"
            );
            assert!(opened.description.is_some(), "row is labelled");
            // The row MUST close: a subagent row that never completes derives a
            // background-task count that holds its parent busy forever.
            let last = mine.last().expect("at least one update");
            assert_eq!(
                last.status,
                SubagentStatus::Complete,
                "the last word on agent {id} must be that it finished"
            );
        }
    }

    #[test]
    fn a_subagents_own_frames_never_become_the_parents_conversation() {
        let (updates, events) = replay_subagent_capture();
        // The capture really does carry the children's own traffic.
        let child_frames = events
            .iter()
            .filter(|e| {
                e.get("agentId").is_some()
                    && !e["type"].as_str().unwrap_or("").starts_with("subagent.")
            })
            .count();
        assert!(
            child_frames >= 10,
            "fixture carries the children's own frames"
        );

        // A subagent's dispatch prompt arrives as `user.message` on this stream.
        // Rendering it would show a message the user never typed.
        assert!(
            !updates
                .iter()
                .any(|u| matches!(u, AgentUpdate::UserText(_))),
            "no subagent prompt may surface as a user message"
        );
        // The children ran `view`; the parent ran `task` and `read_agent`.
        let parent_tools: Vec<&str> = updates
            .iter()
            .filter_map(|u| match u {
                AgentUpdate::ToolUse { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            !parent_tools.contains(&"view"),
            "a subagent's tool call must not render as the parent's: got {parent_tools:?}"
        );
        assert!(
            parent_tools.contains(&"task"),
            "the dispatch itself is the parent's"
        );
        // The children's reports must not be spliced into the parent's text.
        let rendered: String = updates
            .iter()
            .filter_map(|u| match u {
                AgentUpdate::AssistantText(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            !rendered.contains("Contents of"),
            "a subagent's own report leaked into the parent conversation"
        );
        // But its activity still shows up where it belongs — on its row.
        let subs = subagent_updates(&updates);
        assert!(
            subs.iter()
                .any(|s| s.last_tool_name.as_deref() == Some("view")),
            "the child's tool call should light up its row instead"
        );
    }

    #[test]
    fn background_tasks_changed_is_a_content_free_ping() {
        // Verified against two live captures (13 and 61 occurrences): every
        // `session.background_tasks_changed` copilot emits has an EMPTY `data`.
        // There is nothing to translate — no count, no task list, no ids — so
        // the busy/idle story is derived from the `subagent.*` rows instead.
        let (_, events) = replay_subagent_capture();
        let pings: Vec<&Value> = events
            .iter()
            .filter(|e| e["type"] == "session.background_tasks_changed")
            .collect();
        assert!(!pings.is_empty(), "the fixture keeps some");
        for ping in pings {
            assert_eq!(
                ping["data"],
                json!({}),
                "if this ever fails, copilot started carrying background-task \
                 detail and it should be wired through"
            );
            assert!(translate(ping).is_empty());
        }
    }

    // ── the plan: a SQLite table, not a wire payload ───────────────────────

    #[test]
    fn todos_changed_carries_nothing_so_the_plan_is_read_from_the_db() {
        // The live plan-shaped run emitted six of these, all with `data: {}`.
        let ping = json!({ "type": "session.todos_changed", "data": {}, "ephemeral": true });
        assert!(
            translate(&ping).is_empty(),
            "nothing to extract from the ping itself — `handle_event` reads the db"
        );
        // …but the payload probe is real: a future CLI that filled it in works.
        let filled = json!({ "type": "session.todos_changed", "data": {
            "todos": [{ "title": "a", "status": "in_progress" }]
        }});
        assert!(matches!(
            translate(&filled).as_slice(),
            [AgentUpdate::Plan(_)]
        ));
    }

    #[test]
    fn plan_from_todo_rows_maps_copilots_status_vocabulary() {
        // The four values copilot's `todos` table CHECK constraint allows,
        // in the row order the table is read in.
        let rows = vec![
            ("Creating hello.sh".to_string(), "done".to_string()),
            (
                "Making it executable".to_string(),
                "in_progress".to_string(),
            ),
            ("Running it".to_string(), "pending".to_string()),
            ("Publishing it".to_string(), "blocked".to_string()),
        ];
        let plan = plan_from_todo_rows(&rows).expect("four steps");
        assert_eq!(plan.steps.len(), 4);
        assert_eq!(plan.steps[0].content, "Creating hello.sh");
        assert_eq!(plan.steps[0].status, PlanStatus::Completed);
        assert_eq!(plan.steps[1].status, PlanStatus::InProgress);
        assert_eq!(plan.steps[2].status, PlanStatus::Pending);
        // `blocked` has no equivalent: not started is the honest reading, and
        // it must never read as done.
        assert_eq!(plan.steps[3].status, PlanStatus::Pending);
        // An empty table is "no plan", not an empty plan card.
        assert!(plan_from_todo_rows(&[]).is_none());
        assert!(plan_from_todo_rows(&[("  ".to_string(), "pending".to_string())]).is_none());
    }

    #[test]
    fn session_todos_reads_a_real_copilot_session_db() {
        // The schema is copilot's own (`CREATE TABLE todos` from the CLI's
        // session db, verbatim), so this proves the query matches the table the
        // CLI actually ships — column names included.
        let dir = std::env::temp_dir().join(format!("wks-copilot-todos-{}", uuid::Uuid::new_v4()));
        let session = "11111111-2222-3333-4444-555555555555";
        let state = dir.join(".copilot").join("session-state").join(session);
        std::fs::create_dir_all(&state).expect("temp session dir");
        {
            let conn = rusqlite::Connection::open(state.join("session.db")).expect("open");
            conn.execute_batch(
                "CREATE TABLE todos (
                    id TEXT PRIMARY KEY,
                    title TEXT NOT NULL,
                    description TEXT,
                    status TEXT DEFAULT 'pending' CHECK(status IN ('pending', 'in_progress', 'done', 'blocked')),
                    created_at TEXT DEFAULT (datetime('now')),
                    updated_at TEXT DEFAULT (datetime('now'))
                );
                 INSERT INTO todos (id, title, status) VALUES
                   ('create-hello-script', 'Creating hello.sh with echo command', 'done'),
                   ('make-executable', 'Making script executable', 'in_progress'),
                   ('run-hello-script', 'Running the hello.sh script', 'pending');",
            )
            .expect("copilot's own schema");
        }
        let plan = todos_at(&state.join("session.db")).expect("plan read back");
        assert_eq!(plan.steps.len(), 3);
        assert_eq!(plan.steps[0].content, "Creating hello.sh with echo command");
        assert_eq!(plan.steps[0].status, PlanStatus::Completed);
        assert_eq!(plan.steps[1].status, PlanStatus::InProgress);
        assert_eq!(plan.steps[2].status, PlanStatus::Pending);
        // A session that never wrote a todo has no db at all: no plan, no error.
        assert!(todos_at(&state.join("nope.db")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── turn_outcome: the failure-shape guard ──────────────────────────────

    fn good() -> TurnReport {
        TurnReport {
            stderr: String::new(),
            result_exit_code: Some(0),
            process_exit_code: Some(0),
            produced_output: true,
            interrupted: false,
            missing_servers: Vec::new(),
        }
    }

    #[test]
    fn a_clean_turn_is_just_idle() {
        assert_eq!(turn_outcome(&good()), vec![AgentUpdate::Idle]);
    }

    #[test]
    fn stderr_prose_with_exit_zero_is_an_error() {
        // The scout's exact observation: a hard policy refusal printed prose to
        // stderr and the process exited 0. Nothing on stdout said so. Keying on
        // the exit status alone renders a totally failed session as a clean
        // completion — which is what this whole guard exists to prevent.
        let report = TurnReport {
            stderr: "Error: Access denied by policy settings (Request ID: CF9C:…)".into(),
            result_exit_code: Some(0),
            process_exit_code: Some(0),
            produced_output: false,
            ..good()
        };
        assert_eq!(
            turn_outcome(&report),
            vec![
                AgentUpdate::Error(
                    "Error: Access denied by policy settings (Request ID: CF9C:…)".into()
                ),
                AgentUpdate::Idle
            ]
        );
    }

    #[test]
    fn what_a_turn_that_went_well_wrote_to_stderr_is_no_error() {
        let report = TurnReport {
            stderr: "Package extraction took 5170ms".into(),
            ..good()
        };
        assert_eq!(turn_outcome(&report), vec![AgentUpdate::Idle]);
    }

    #[test]
    fn a_rejected_model_is_an_error_not_a_silent_idle() {
        // Live-verified failure: `--model <id>` that the account can't use exits
        // 1 with prose on stderr and NO `result` event on stdout at all.
        let report = TurnReport {
            stderr: "Error: Model \"gpt-5-mini\" from --model flag is not available.".into(),
            result_exit_code: None,
            process_exit_code: Some(1),
            produced_output: false,
            ..good()
        };
        let out = turn_outcome(&report);
        assert!(matches!(out[0], AgentUpdate::Error(_)));
        assert_eq!(out[1], AgentUpdate::Idle);
    }

    #[test]
    fn a_missing_result_event_is_an_error_even_on_exit_zero() {
        // No stderr, exit 0, but the terminal `result` frame never arrived: the
        // process died mid-turn. "Looks fine" is exactly the wrong answer.
        let report = TurnReport {
            result_exit_code: None,
            produced_output: true,
            ..good()
        };
        assert_eq!(
            turn_outcome(&report),
            vec![
                AgentUpdate::Error(
                    "copilot exited without completing the turn (no `result` event)".into()
                ),
                AgentUpdate::Idle
            ]
        );
    }

    #[test]
    fn a_nonzero_result_exit_code_is_an_error() {
        let report = TurnReport {
            result_exit_code: Some(2),
            ..good()
        };
        assert_eq!(
            turn_outcome(&report),
            vec![
                AgentUpdate::Error("copilot reported the turn failed (exitCode 2)".into()),
                AgentUpdate::Idle
            ]
        );
    }

    #[test]
    fn a_turn_that_produced_nothing_is_an_error() {
        let report = TurnReport {
            produced_output: false,
            ..good()
        };
        assert_eq!(
            turn_outcome(&report),
            vec![
                AgentUpdate::Error("copilot finished the turn without producing any output".into()),
                AgentUpdate::Idle
            ]
        );
    }

    #[test]
    fn an_interrupted_turn_is_not_a_failure() {
        // The user hit stop. An incomplete turn is the expected outcome, and a
        // scary red error would be wrong.
        let report = TurnReport {
            interrupted: true,
            result_exit_code: None,
            process_exit_code: None,
            produced_output: false,
            stderr: "some teardown noise".into(),
            missing_servers: Vec::new(),
        };
        assert_eq!(turn_outcome(&report), vec![AgentUpdate::Idle]);
    }

    #[test]
    fn idle_always_comes_last_so_the_pane_is_released() {
        for report in [
            good(),
            TurnReport {
                stderr: "boom".into(),
                ..good()
            },
            TurnReport {
                result_exit_code: None,
                ..good()
            },
            TurnReport {
                process_exit_code: Some(9),
                ..good()
            },
        ] {
            let out = turn_outcome(&report);
            assert_eq!(
                out.last(),
                Some(&AgentUpdate::Idle),
                "a turn must always end Idle so the session returns to Input: {report:?}"
            );
        }
    }

    // ── argv ───────────────────────────────────────────────────────────────

    fn argv_for(yolo: bool, model: Option<&str>, effort: Option<&str>) -> Vec<String> {
        turn_argv(&TurnArgs {
            prompt: "do the thing",
            session_id: "11111111-2222-3333-4444-555555555555",
            model,
            effort,
            yolo,
            mcp_config: None,
            mcp_servers: &[],
            extra_args: &[],
        })
    }

    #[test]
    fn argv_pins_the_session_id_on_every_turn() {
        // This one flag is what makes the whole one-shot design work: it creates
        // the session on turn 1 and resumes it on every later turn.
        let argv = argv_for(false, None, None);
        let idx = argv.iter().position(|a| a == "--session-id").unwrap();
        assert_eq!(argv[idx + 1], "11111111-2222-3333-4444-555555555555");
    }

    #[test]
    fn argv_never_shares_or_exports_the_session() {
        // A dispatched worker gisting a private repo's transcript, or a session
        // drivable from github.com, are both one flag away. Refuse explicitly.
        for yolo in [false, true] {
            let argv = argv_for(yolo, Some("auto"), Some("high"));
            for banned in ["--share", "--share-gist", "--remote", "--remote-export"] {
                assert!(
                    !argv.iter().any(|a| a == banned),
                    "{banned} must never be passed"
                );
            }
            for required in ["--no-remote", "--no-remote-export", "--no-auto-update"] {
                assert!(
                    argv.iter().any(|a| a == required),
                    "{required} must always be passed"
                );
            }
        }
    }

    #[test]
    fn yolo_is_the_only_thing_that_lifts_path_confinement() {
        // Verified against the CLI: with no allow flags tools still RUN but
        // writes outside the cwd come back `{"code":"denied"}`; `--allow-all`
        // lifts tools + paths + urls. That is the real two-tier mapping behind
        // the ask/yolo pill for this provider.
        let ask = argv_for(false, None, None);
        assert!(!ask.iter().any(|a| a.starts_with("--allow-all")));
        let yolo = argv_for(true, None, None);
        assert!(yolo.iter().any(|a| a == "--allow-all"));
    }

    #[test]
    fn model_and_effort_are_omitted_when_blank() {
        let argv = argv_for(false, Some("   "), Some(""));
        assert!(!argv.iter().any(|a| a == "--model"));
        assert!(!argv.iter().any(|a| a == "--effort"));

        let argv = argv_for(false, Some("auto"), Some("xhigh"));
        let m = argv.iter().position(|a| a == "--model").unwrap();
        assert_eq!(argv[m + 1], "auto");
        let e = argv.iter().position(|a| a == "--effort").unwrap();
        assert_eq!(argv[e + 1], "xhigh");
    }

    /// A profile's extra argv lands on the turn, AFTER everything the daemon
    /// insists on — so an extra arg can never un-say `--no-remote`.
    #[test]
    fn a_profiles_extra_argv_rides_the_turn_last() {
        let extra = vec!["--banner".to_string()];
        let argv = turn_argv(&TurnArgs {
            prompt: "p",
            session_id: "s",
            model: None,
            effort: None,
            yolo: false,
            mcp_config: None,
            mcp_servers: &[],
            extra_args: &extra,
        });
        assert_eq!(argv.last().unwrap(), "--banner");
        assert!(argv.contains(&"--no-remote".to_string()));
    }

    #[test]
    fn mcp_config_rides_in_as_an_at_prefixed_path() {
        let argv = turn_argv(&TurnArgs {
            prompt: "p",
            session_id: "s",
            model: None,
            effort: None,
            yolo: false,
            mcp_config: Some(std::path::Path::new("/tmp/wks.json")),
            mcp_servers: &[],
            extra_args: &[],
        });
        let i = argv
            .iter()
            .position(|a| a == "--additional-mcp-config")
            .unwrap();
        assert_eq!(argv[i + 1], "@/tmp/wks.json");
    }

    /// The facade is REGISTERED by `--additional-mcp-config` and made CALLABLE
    /// by `--allow-tool`. Registering without granting is the shape of bug that
    /// makes a Copilot Fleet Manager look healthy and dispatch nothing: `-p`
    /// cannot prompt, so an unapproved MCP call is denied outright rather than
    /// parked. Pinned per server name, at the ask tier, which is where it bites.
    #[test]
    fn the_registered_facade_servers_are_allowed_to_run_at_the_ask_tier() {
        let servers = vec!["workspacer".to_string(), "workspacer_ask".to_string()];
        let argv = turn_argv(&TurnArgs {
            prompt: "p",
            session_id: "s",
            model: None,
            effort: None,
            yolo: false,
            mcp_config: Some(std::path::Path::new("/tmp/wks.json")),
            mcp_servers: &servers,
            extra_args: &[],
        });
        let granted: Vec<&String> = argv
            .iter()
            .enumerate()
            .filter(|(_, a)| *a == "--allow-tool")
            .map(|(i, _)| &argv[i + 1])
            .collect();
        assert_eq!(granted, vec!["workspacer", "workspacer_ask"]);
        // The grant is scoped to the facade, NOT a blanket bypass: path/url
        // confinement is what still separates the ask tier from yolo.
        assert!(!argv.iter().any(|a| a.starts_with("--allow-all")));
    }

    /// No facade, no grant. A plain Copilot worker with neither the facade nor
    /// the ask shim must not pick up an allow-list it has no use for.
    #[test]
    fn a_session_with_no_mcp_config_gets_no_tool_grants() {
        let argv = argv_for(false, None, None);
        assert!(!argv.iter().any(|a| a == "--allow-tool"));
    }

    // ── MCP config + the dynamic capability cliff ──────────────────────────

    #[test]
    fn mcp_config_registers_facade_and_ask_over_http() {
        let doc = mcp_config(
            Some("http://127.0.0.1:9/mcp/tok"),
            Some("http://127.0.0.1:9/mcp/ask/s1"),
        )
        .expect("both servers");
        assert_eq!(doc["mcpServers"]["workspacer"]["type"], "http");
        assert_eq!(
            doc["mcpServers"]["workspacer"]["url"],
            "http://127.0.0.1:9/mcp/tok"
        );
        assert_eq!(
            doc["mcpServers"]["workspacer"]["timeout"],
            workspacer_kernel::AGENT_TOOL_SECONDS * 1000
        );
        assert_eq!(
            doc["mcpServers"]["workspacer_ask"]["url"],
            "http://127.0.0.1:9/mcp/ask/s1"
        );
        // The ask endpoint parks on a human; a default request timeout would
        // kill the question the instant it was asked.
        assert_eq!(
            doc["mcpServers"]["workspacer_ask"]["timeout"],
            21_600_000u64
        );

        // A plain (non-supervisor) session still gets the ask endpoint.
        let doc = mcp_config(None, Some("http://x/ask")).expect("ask only");
        assert!(doc["mcpServers"].get("workspacer").is_none());
        assert!(doc["mcpServers"].get("workspacer_ask").is_some());

        // Nothing to register → no config file, no flag.
        assert!(mcp_config(None, None).is_none());
    }

    #[test]
    fn a_facade_that_did_not_attach_is_detected() {
        // Copilot's capability surface is the only DYNAMIC one in the fleet: an
        // org policy can disable third-party MCP servers, and the CLI then just
        // reports `servers: []` and carries on working. Silence there is what
        // makes a facade-less supervisor indistinguishable from a real one.
        let expected = vec!["workspacer".to_string(), "workspacer_ask".to_string()];

        // The policy-blocked shape the scout captured.
        assert_eq!(
            missing_mcp_servers(&expected, &json!({ "servers": [] })),
            vec!["workspacer".to_string(), "workspacer_ask".to_string()]
        );

        // The healthy shape, captured live once the policy allowed it.
        let ok = json!({ "servers": [
            { "name": "github-mcp-server", "status": "connected", "source": "builtin" },
            { "name": "workspacer", "status": "connected" },
            { "name": "workspacer_ask", "status": "connected" }
        ] });
        assert!(missing_mcp_servers(&expected, &ok).is_empty());

        // Present but not connected is still missing.
        let half = json!({ "servers": [
            { "name": "workspacer", "status": "failed" },
            { "name": "workspacer_ask", "status": "connected" }
        ] });
        assert_eq!(
            missing_mcp_servers(&expected, &half),
            vec!["workspacer".to_string()]
        );

        // Still connecting is not missing: the settled status arrives in an
        // event of its own, and only a failed one is worth an error.
        let connecting = json!({ "servers": [
            { "name": "workspacer", "status": "pending" },
            { "name": "workspacer_ask", "status": "pending" }
        ] });
        assert!(missing_mcp_servers(&expected, &connecting).is_empty());
        // One it tried and could not reach is no policy.
        assert!(could_not_connect("workspacer", &half));
        assert!(!could_not_connect("workspacer", &json!({ "servers": [] })));
        let refused = json!({
            "serverName": "workspacer_ask", "status": "failed",
            "error": "transport failure", "errorClassification": "os_connection_refused",
        });
        assert!(could_not_connect("workspacer_ask", &refused));
        assert!(!could_not_connect("workspacer", &refused));

        let settled = |name: &str, status: &str| {
            failed_mcp_server(&expected, &json!({"serverName": name, "status": status}))
        };
        assert_eq!(settled("workspacer", "connected"), None);
        assert_eq!(
            settled("workspacer", "failed").as_deref(),
            Some("workspacer")
        );
        assert_eq!(settled("someone-elses", "failed"), None);

        // Nothing registered → nothing can be missing.
        assert!(missing_mcp_servers(&[], &json!({ "servers": [] })).is_empty());
    }
}
