//! OpenCode adapter — translate `opencode serve` events into claudemon's
//! session model.
//!
//! OpenCode exposes a headless HTTP server (`opencode serve`, default
//! 127.0.0.1:4096, OpenAPI 3.1) and a Server-Sent-Events stream at `GET /event`
//! whose frames are `{ "type": "<entity>.<action>", "properties": { … } }`
//! (e.g. `session.idle`, `message.part.updated`, `permission.updated`). The
//! stream carries 80+ event types and evolves quickly, so the translator below
//! is deliberately *defensive*: it recognizes the events that map onto our
//! model and ignores everything else (rather than failing on unknown shapes).
//!
//! The pure `translate` is unit-tested. The live client that spawns
//! `opencode serve`, creates a session, posts prompts, and pumps the SSE stream
//! through `translate` + the shared `apply_updates` needs a real `opencode`
//! binary to validate end-to-end.

use crate::background_process::BackgroundCommand;
use crate::child_env::SanitizeChildEnvironment;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use futures_util::StreamExt;
use serde_json::Value;
use tokio::process::Command;
use tokio::sync::mpsc;

use super::port::Port;
use super::updates::{conversation_item_at, now_rfc3339};
use super::{apply_updates, note_user_send, set_mode, AgentUpdate, Facade, ModelInfo, UsageAcc};
use crate::protocol::Signal;
use crate::session::conversation::ConversationItem;
use crate::session::state::{
    Pending, PendingOwner, PendingWrite, SessionMode, SubagentStatus, SubagentUpdate,
};
use crate::session::{ConversationStore, ModelSwitch, SessionStore};
use crate::wrapper::pty;

mod children;
mod outbox;
mod taken;
use children::Children;
use outbox::{Message, Outbox};
use taken::Taken;

/// List the models OpenCode can launch with (cached; see [`super::cached_or_fetch`]).
pub async fn list_models(bin: &str, cwd: &str) -> anyhow::Result<Vec<ModelInfo>> {
    let (owned_bin, owned_cwd) = (bin.to_owned(), cwd.to_owned());
    super::cached_or_refresh(format!("opencode:{bin}"), async move {
        fetch_models(&owned_bin, &owned_cwd).await
    })
    .await
}

/// Live query: shell out to `opencode models`, which prints one `provider/model`
/// id per line for every provider it knows about. The ids are exactly what
/// `--model` / the message `model` field accept, so the picker round-trips them.
async fn fetch_models(bin: &str, cwd: &str) -> anyhow::Result<Vec<ModelInfo>> {
    // Same 10s ceiling the codex/pi listings use: `output()` waits for EOF on
    // stdout, so a binary that never exits would otherwise buffer this request
    // (and its task) forever. `kill_on_drop` reaps the child when we time out.
    let child = Command::new(bin)
        .arg("models")
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .scrub_host_authority()
        .no_console_window()
        .spawn()
        .with_context(|| format!("running `{bin} models`"))?;
    let out = tokio::time::timeout(std::time::Duration::from_secs(10), child.wait_with_output())
        .await
        .context("timed out listing opencode models")?
        .with_context(|| format!("running `{bin} models`"))?;
    if !out.status.success() {
        anyhow::bail!("`{bin} models` exited with {}", out.status);
    }
    let models = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && l.contains('/'))
        .map(|id| ModelInfo {
            id: id.to_string(),
            label: id.to_string(),
            default: false,
            effort_levels: vec![],
            // `opencode models` lists ids only — no effort metadata at all.
            default_effort: None,
            default_context_window: None,
            max_context_window: None,
            effective_context_window_percent: None,
        })
        .collect();
    Ok(models)
}

/// The opencode session an event belongs to, when it says.
///
/// `/event` is a SERVER-wide stream, not a session one: every session alive on
/// that `opencode serve` shares it, and a subagent is a whole session of its
/// own (the `task` tool creates a child, which is why the TUI has
/// `sessionParent()` / `childNext()` navigation). So the id has to be read
/// before an event is folded into anybody's conversation.
///
/// The three shapes are opencode's own, read off the shipped binary rather than
/// guessed: `session.*` carries `properties.sessionID`, `message.updated`
/// carries it both there and on `properties.info.sessionID`, and
/// `message.part.updated` carries it only on `properties.part.sessionID`.
/// opencode's own headless client filters the same way
/// (`if (L.properties.sessionID !== j.sessionID) return`).
fn event_session_id(event: &Value) -> Option<&str> {
    let props = event.get("properties")?;
    props
        .get("sessionID")
        .and_then(Value::as_str)
        .or_else(|| {
            ["info", "part", "message"].iter().find_map(|k| {
                props
                    .get(*k)
                    .and_then(|v| v.get("sessionID"))
                    .and_then(Value::as_str)
            })
        })
        .or_else(|| {
            // `session.*` events carry the session OBJECT, whose own `id` is
            // the session id. Read only for those types: a bare `properties.id`
            // means something else entirely elsewhere — on `permission.updated`
            // it is the permission's id, and treating that as a foreign session
            // would silently swallow every approval this adapter exists to
            // surface.
            event
                .get("type")
                .and_then(Value::as_str)
                .filter(|t| t.starts_with("session."))
                .and_then(|_| props.get("info").or(Some(props)))
                .and_then(|v| v.get("id"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// [`translate`], but told which session is OURS.
///
/// An event stamped with a DIFFERENT session id is a subagent's own traffic and
/// must never reach the parent's conversation — its assistant text would render
/// as the parent's answer and its tool calls as the parent's work. (Copilot's
/// adapter shuts the same door for the same reason; see `copilot::translate`.)
/// The child still gets to move its row: [`child_activity`] turns its parts
/// into "what that agent is doing now".
///
/// An event with NO session id at all is kept, deliberately. This filter is a
/// safety net over a stream that "carries 80+ event types and evolves quickly",
/// and dropping the unstamped ones would mean a shape we simply haven't seen
/// goes silently missing — the failure the rest of this adapter is written to
/// avoid.
pub fn translate_scoped(event: &Value, own_session: Option<&str>) -> Vec<AgentUpdate> {
    if let (Some(mine), Some(theirs)) = (own_session, event_session_id(event)) {
        if mine != theirs {
            return child_activity(event, theirs);
        }
    }
    translate(event)
}

/// What a subagent session's own event contributes to the PARENT's snapshot:
/// a line on that agent's row, and nothing else.
///
/// Keyed by the child's session id, which is what the `task` call's row goes
/// by too ([`subagent_from_task`]), and its chat ([`children`]).
///
/// What it asks permission for is the user's to answer as the parent's is:
/// the child waits for that, and the parent for the child.
fn child_activity(event: &Value, child_session: &str) -> Vec<AgentUpdate> {
    let ty = event.get("type").and_then(Value::as_str).unwrap_or("");
    if matches!(ty, "permission.asked" | "permission.updated") {
        return translate(event);
    }
    // The two ways a child's turn ends, and the row's only chances to close. A
    // row that never closes is what holds a parent busy forever (6d795cc2).
    //
    // The error is kept as the row's last word rather than raised as the
    // parent's: routing it to `AgentUpdate::Error` would put a message the
    // PARENT never hit on the parent's card, and a session that is still
    // working fine would read as failed.
    if ty == "session.idle" || ty == "session.error" {
        return vec![AgentUpdate::Subagent(SubagentUpdate {
            id: child_session.to_string(),
            agent_type: None,
            status: SubagentStatus::Complete,
            description: None,
            tool_use_id: None,
            model: None,
            last_tool_name: (ty == "session.error").then(|| "error".to_string()),
            last_tool_summary: event
                .get("properties")
                .and_then(|p| p.get("error"))
                .and_then(failure)
                .and_then(|failure| match failure {
                    AgentUpdate::Error(why) => Some(why),
                    _ => None,
                }),
        })];
    }
    let props = event.get("properties");
    let info = props.and_then(|p| p.get("info"));
    if ty == "session.created" {
        let text = |key: &str| info.and_then(|info| info.get(key)).and_then(Value::as_str);
        return vec![AgentUpdate::Subagent(SubagentUpdate {
            id: child_session.to_string(),
            agent_type: Some(text("agent").unwrap_or("task").to_owned()),
            status: SubagentStatus::Running,
            // "look around (@general subagent)"
            description: text("title").map(|title| {
                title
                    .rsplit_once(" (@")
                    .map_or(title, |(title, _)| title)
                    .to_owned()
            }),
            tool_use_id: None,
            model: None,
            last_tool_name: None,
            last_tool_summary: None,
        })];
    }
    let part = props.and_then(|p| p.get("part"));
    // Only a tool part re-asserts Running, and only because a tool cannot start
    // after its session went idle. Text/usage parts are dropped: re-opening a
    // closed row on a late frame is exactly the flap that bug fixed.
    let Some(tool) = part
        .filter(|p| p.get("type").and_then(Value::as_str) == Some("tool"))
        .and_then(|p| p.get("tool").and_then(Value::as_str))
    else {
        return Vec::new();
    };
    vec![AgentUpdate::Subagent(SubagentUpdate {
        id: child_session.to_string(),
        // The child session's message names the agent that owns it.
        agent_type: info
            .and_then(|i| i.get("agent"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        status: SubagentStatus::Running,
        description: None,
        tool_use_id: None,
        model: None,
        last_tool_name: Some(tool.to_string()),
        last_tool_summary: None,
    })]
}

/// Translate one OpenCode SSE event into zero or more typed updates. Pure and
/// total: unknown event types and missing fields yield an empty/partial result
/// rather than an error.
///
/// Session-agnostic: callers driving a real session want
/// [`translate_scoped`], which also keeps other sessions' traffic out.
pub fn translate(event: &Value) -> Vec<AgentUpdate> {
    let ty = event.get("type").and_then(Value::as_str).unwrap_or("");
    let props = event.get("properties").cloned().unwrap_or(Value::Null);
    let mut out = Vec::new();

    match ty {
        "session.idle" => out.push(AgentUpdate::Idle),

        "session.error" => out.push(
            failure(props.get("error").unwrap_or(&props))
                .unwrap_or_else(|| AgentUpdate::Error("session error".into())),
        ),

        // `permission.asked`, once `permission.updated`, surfaces a pending
        // Approval. `permission.replied` signals an already-*resolved* permission (answered in the Term, or our own
        // reply echoed back on the /event stream); mapping it to PermissionPending
        // would re-open an answered permission and wedge the session in Approval mode.
        "permission.asked" | "permission.updated" => {
            // A string there is the kind of the request, not the request.
            let p = props
                .get("permission")
                .filter(|permission| permission.is_object())
                .unwrap_or(&props);
            let id = p
                .get("id")
                .or_else(|| p.get("permissionID"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let tool = p
                .get("title")
                .and_then(Value::as_str)
                .or_else(|| p.get("type").and_then(Value::as_str))
                .or_else(|| p.get("permission").and_then(Value::as_str))
                .map(str::to_owned);
            let summary = p
                .get("metadata")
                .and_then(|m| m.get("command"))
                .and_then(Value::as_str)
                .or_else(|| p.get("description").and_then(Value::as_str))
                .map(str::to_owned)
                .or_else(|| {
                    let patterns = p.get("patterns")?.as_array()?;
                    let patterns: Vec<&str> = patterns.iter().filter_map(Value::as_str).collect();
                    (!patterns.is_empty()).then(|| patterns.join(", "))
                });
            out.push(AgentUpdate::PermissionPending {
                id,
                tool,
                summary,
                raw: p.clone(),
            });
        }

        // Both the streamed-part event and the whole-message event indicate the
        // agent is working; pull text / tool / usage out of whichever shape the
        // event carries.
        "message.updated" | "message.part.updated" => {
            out.push(AgentUpdate::Busy);
            if let Some(part) = props.get("part") {
                translate_part(part, &props, &mut out);
            }
            if let Some(info) = props.get("info").or_else(|| props.get("message")) {
                if let Some(u) = usage_from(info) {
                    out.push(u);
                }
            }
        }

        _ => {}
    }

    out
}

/// What the server says went wrong. A stopped turn is an error to it, not to
/// the user.
fn failure(error: &Value) -> Option<AgentUpdate> {
    if error["name"] == "MessageAbortedError" {
        return Some(AgentUpdate::Interrupted);
    }
    error
        .pointer("/data/message")
        .or_else(|| error.get("message"))
        .or_else(|| error.get("data"))
        .and_then(Value::as_str)
        .map(|why| AgentUpdate::Error(why.to_owned()))
}

/// Map a message Part (`text` / `tool` / `step-finish` / …) to updates.
fn translate_part(part: &Value, props: &Value, out: &mut Vec<AgentUpdate>) {
    let kind = part.get("type").and_then(Value::as_str).unwrap_or("");
    let role = part
        .get("role")
        .and_then(Value::as_str)
        .or_else(|| props.get("role").and_then(Value::as_str));
    match kind {
        "text" => {
            if let Some(text) = part
                .get("delta")
                .and_then(Value::as_str)
                .or_else(|| part.get("text").and_then(Value::as_str))
            {
                if !text.is_empty() {
                    if role == Some("user") {
                        out.push(AgentUpdate::UserText(text.to_string()));
                    } else {
                        out.push(AgentUpdate::AssistantText(text.to_string()));
                    }
                }
            }
        }
        "tool" => {
            // The part's: a model may use a call id again in a later turn.
            let id = part
                .get("id")
                .and_then(Value::as_str)
                .or_else(|| part.get("callID").and_then(Value::as_str))
                .unwrap_or("")
                .to_string();
            let name = part
                .get("tool")
                .and_then(Value::as_str)
                .or_else(|| part.get("name").and_then(Value::as_str))
                .unwrap_or("tool")
                .to_string();
            let input = part
                .get("state")
                .and_then(|s| s.get("input"))
                .or_else(|| part.get("input"))
                .cloned()
                .unwrap_or(Value::Null);

            // OpenCode's plan. `todowrite` (registered as `tool/todowrite`, and
            // the only todo tool it ships) takes `{ todos: [{ content, status
            // }] }` — the shape [`super::plan_from_value`] already reads, which
            // is why this is three lines and not a parser.
            //
            // It replaces the tool card rather than joining it, the same
            // treatment Claude's TodoWrite gets: the plan IS the render, and a
            // second "todowrite(…)" row beside it is the same list twice.
            if name == "todowrite" {
                if let Some(plan) = super::plan_from_value(&input) {
                    out.push(AgentUpdate::Plan(plan));
                    return;
                }
            }

            // OpenCode's subagents. `task` dispatches one — its call carries
            // `subagent_type` and `description` (read off the shipped binary's
            // own renderer for this tool). The child then runs as a separate
            // opencode session on the same server; see [`child_activity`].
            //
            // The row is emitted ALONGSIDE the tool card, not instead of it:
            // unlike the plan, the `task` call is a real action of the parent's
            // and belongs in its timeline.
            if name == "task" {
                if let Some(update) = subagent_from_task(&id, &input, part) {
                    out.push(AgentUpdate::Subagent(update));
                }
            }
            out.push(AgentUpdate::ToolUse { id, name, input });
        }
        "step-finish" | "step_finish" => {
            if let Some(u) = usage_from(part) {
                out.push(u);
            }
        }
        _ => {}
    }
}

/// A `task` tool part → the subagent row it dispatched.
///
/// Keyed by the session the call runs in, which the part names as soon as there
/// is one: a call still waiting, or refused, has no subagent. The tool card's id
/// nests the row under its own card in the GUI. Status comes from the part's own state — opencode's tool
/// states are `pending` / `running` / `completed` / `error` (its
/// `ToolStatePending`/`Running`/`Completed`/`Error` schema); only the first two
/// are live, and anything else closes the row. `pending` counts as live because
/// a call that has been made but not yet run is still work the parent is
/// waiting on, and because a row that opens late can look like it never opened.
fn subagent_from_task(id: &str, input: &Value, part: &Value) -> Option<SubagentUpdate> {
    if id.is_empty() {
        return None;
    }
    let state = part.get("state");
    let child = (part.pointer("/state/metadata/sessionId"))
        .and_then(Value::as_str)
        .filter(|child| !child.is_empty())?;
    let status = match state
        .and_then(|s| s.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("running")
    {
        "pending" | "running" => SubagentStatus::Running,
        _ => SubagentStatus::Complete,
    };
    Some(SubagentUpdate {
        id: child.to_string(),
        agent_type: input
            .get("subagent_type")
            .and_then(Value::as_str)
            .map(str::to_owned),
        status,
        description: input
            .get("description")
            .and_then(Value::as_str)
            // The state's `title` is opencode's own fallback label for the call
            // in exactly this spot, so it is the right second choice.
            .or_else(|| state.and_then(|s| s.get("title")).and_then(Value::as_str))
            .map(str::to_owned),
        tool_use_id: Some(id.to_string()),
        model: None,
        last_tool_name: Some("task".to_string()),
        last_tool_summary: (status == SubagentStatus::Complete)
            .then(|| {
                state
                    .and_then(|s| s.get("error").or_else(|| s.get("output")))
                    .and_then(Value::as_str)
                    .map(|s| s.chars().take(160).collect::<String>())
            })
            .flatten(),
    })
}

/// Extract a `Usage` update from any object carrying `tokens` / `cost` /
/// `modelID` (a message info or a step-finish part).
fn usage_from(v: &Value) -> Option<AgentUpdate> {
    let tokens = v.get("tokens");
    let input = tokens.and_then(|t| t.get("input")).and_then(Value::as_u64);
    let output = tokens.and_then(|t| t.get("output")).and_then(Value::as_u64);
    let cache = tokens.and_then(|t| t.get("cache"));
    let cache_read = cache.and_then(|c| c.get("read")).and_then(Value::as_u64);
    let cache_write = cache.and_then(|c| c.get("write")).and_then(Value::as_u64);
    let cost = v.get("cost").and_then(Value::as_f64);
    let model = v
        .get("modelID")
        .or_else(|| v.get("model"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    if input.is_none() && output.is_none() && cost.is_none() && model.is_none() {
        return None;
    }
    // Context occupancy of the step that just finished: prompt side (input +
    // both cache tiers) plus what it generated. OpenCode doesn't report the
    // model's window; the status line falls back to the window table.
    let context_tokens = if input.is_some() || output.is_some() {
        Some(
            input.unwrap_or(0)
                + output.unwrap_or(0)
                + cache_read.unwrap_or(0)
                + cache_write.unwrap_or(0),
        )
    } else {
        None
    };
    Some(AgentUpdate::Usage {
        model,
        input_tokens: input,
        output_tokens: output,
        cached_input_tokens: None,
        cost_usd: cost,
        context_tokens,
        context_window: None,
    })
}

// ── Provider port ───────────────────────────────────────────────────────────

/// OpenCode's [`ProviderAdapter`](super::adapter::ProviderAdapter): a managed
/// driver with a live model catalog and nothing else the engine branches on.
pub struct OpenCodeAdapter;

/// The one OpenCode adapter, returned by [`super::adapter::managed_adapter`].
pub static ADAPTER: OpenCodeAdapter = OpenCodeAdapter;

impl super::adapter::ProviderAdapter for OpenCodeAdapter {
    fn provider(&self) -> crate::session::state::Provider {
        crate::session::state::Provider::OpenCode
    }

    /// OpenCode has no system-prompt channel wired: the first prompt
    /// carries them.
    fn prepends_instructions(&self) -> bool {
        true
    }

    fn spawn(&self, launch: super::adapter::ManagedLaunch<'_>) {
        spawn_session(
            launch.store.clone(),
            launch.conv.clone(),
            launch.session_id.to_string(),
            launch.payload.cwd.clone(),
            launch.payload.model.clone(),
            launch.bin,
            launch.payload.yolo,
            launch.facade,
        )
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

// ── Live client ─────────────────────────────────────────────────────────────

/// Spawn and drive an OpenCode-managed session in the background. Returns
/// immediately; the session's id is already registered in `store` by the
/// caller, so the UI shows it even while `opencode serve` is still booting.
// Mirrors the shared provider spawn signature (see codex::spawn_session).
#[allow(clippy::too_many_arguments)]
pub fn spawn_session(
    store: SessionStore,
    conv: ConversationStore,
    session_id: String,
    cwd: String,
    model: Option<String>,
    bin: String,
    yolo: bool,
    facade: Facade,
) {
    // Claimed before the task starts: on a restart this driver's tail can
    // outlive its own lifetime, and must not tear down a successor.
    let generation = store.claim_generation(&session_id);
    tokio::spawn(async move {
        if let Err(err) = run_session(
            &store,
            &conv,
            &session_id,
            &cwd,
            model,
            &bin,
            yolo,
            &facade,
            None,
        )
        .await
        {
            tracing::warn!(?err, session = %session_id, "opencode managed session ended with error");
        }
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

/// Merge workspacer's remote MCP servers into the cwd's `opencode.json` so
/// `opencode serve` loads them. Preserves any existing config; only sets the
/// named `mcp.<name>` entries. One read-merge-write for all entries — OpenCode
/// only reads the file at boot, and a single write keeps a crash between two
/// writes from leaving a half-registered pair.
fn write_opencode_mcp(cwd: &str, servers: &[(&str, Value)]) {
    let path = std::path::Path::new(cwd).join("opencode.json");
    let mut root = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    for (name, entry) in servers {
        root["mcp"][*name] = entry.clone();
    }
    if let Ok(text) = serde_json::to_string_pretty(&root) {
        if let Err(err) = std::fs::write(&path, text) {
            tracing::warn!(
                ?err,
                "writing opencode.json for workspacer MCP servers failed"
            );
        }
    }
}

/// The `mcp.workspacer_ask` entry: the daemon's per-session AskUserQuestion
/// endpoint (see `daemon::mcp_ask`), OpenCode's stand-in for Claude's native
/// tool. The explicit `timeout` is the point: OpenCode's remote-MCP request
/// timeout defaults to 5 seconds, which would kill a question the instant it
/// parks — a real answer can legitimately take hours, so we match the
/// endpoint's own 6h answer window (codex parity: `tool_timeout_sec=21600`).
fn ask_mcp_entry(session_id: &str) -> Option<Value> {
    let api_base = crate::daemon::API_BASE.get()?;
    Some(serde_json::json!({
        "type": "remote",
        "url": format!("{api_base}/mcp/ask/{session_id}"),
        "enabled": true,
        "timeout": 21_600_000u64, // ms
    }))
}

/// Split a picker model id (`provider/model`) into the object OpenCode's message
/// API expects (`{ providerID, modelID }`). Returns None when the id has no
/// provider prefix, so the caller omits the field and OpenCode keeps its default
/// rather than sending a malformed ref. Only the first `/` splits the provider
/// off — model ids may themselves contain slashes.
fn model_ref(id: &str) -> Option<Value> {
    let (provider, model) = id.split_once('/')?;
    if provider.is_empty() || model.is_empty() {
        return None;
    }
    Some(serde_json::json!({ "providerID": provider, "modelID": model }))
}

/// Best-effort: set the shared session's model server-wide (`POST
/// /api/session/:id/model`, whose `ModelRef` uses `{ providerID, id }`). Our own
/// turns already carry the model per-message; this also moves the model the
/// attached TUI shows, so both views of the hybrid session agree. Failure is
/// non-fatal — the per-message override still governs what we send.
fn set_session_model(client: &reqwest::Client, base: &str, oc_id: &str, id: &str) {
    let Some((provider, model)) = id.split_once('/') else {
        return;
    };
    if provider.is_empty() || model.is_empty() {
        return;
    }
    // Note: no `/api` prefix — every other OpenCode endpoint (session create,
    // message, permissions, event, health) posts to `{base}/…` directly, so the
    // stray prefix here made the model switch silently 404.
    let url = format!("{base}/session/{oc_id}/model");
    let body = serde_json::json!({ "model": { "providerID": provider, "id": model } });
    let c = client.clone();
    tokio::spawn(async move {
        if let Err(err) = c.post(url).json(&body).send().await {
            tracing::warn!(?err, "opencode session model set failed");
        }
    });
}

/// POST a permission reply to OpenCode: `once` (allow this time) or `reject`.
/// Mirrors the SDK's `SessionPermissionService.Respond`.
fn reply_permission(client: &reqwest::Client, base: &str, asked: &ParkedPermission, approve: bool) {
    let url = format!("{base}/session/{}/permissions/{}", asked.session, asked.id);
    let body = serde_json::json!({ "response": if approve { "once" } else { "reject" } });
    let c = client.clone();
    tokio::spawn(async move {
        if let Err(err) = c.post(url).json(&body).send().await {
            tracing::warn!(?err, "opencode permission reply failed");
        }
    });
}

/// Stop the running turn. Fire-and-forget like the other posts: the abort's
/// effect arrives on the /event stream as `session.idle`, which translate()
/// maps to Idle, so the mode stays as it is here.
fn abort(client: &reqwest::Client, base: &str, oc_id: &str) {
    let c = client.clone();
    let url = format!("{base}/session/{oc_id}/abort");
    tokio::spawn(async move {
        if let Err(err) = c.post(url).send().await {
            tracing::warn!(?err, "opencode abort POST failed");
        }
    });
}

/// A permission request parked awaiting the user's decision. The store's pending
/// is a single slot, so only the FIFO *head* is surfaced as the displayed card;
/// later requests (parallel tool calls) wait parked and re-surface via
/// [`resolve_permission`] when the head is answered — keeping the displayed card
/// and the answered request in sync (mirrors codex/claude_stream discipline).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct ParkedPermission {
    id: String,
    /// The OpenCode session that asks: ours, or a subagent's.
    session: String,
    tool: Option<String>,
    summary: Option<String>,
    raw: Value,
}

/// Surface a parked permission as the session's pending Approval card.
fn surface_permission(
    store: &SessionStore,
    session_id: &str,
    cur_mode: &mut SessionMode,
    parked: &ParkedPermission,
) {
    set_mode(
        store,
        session_id,
        SessionMode::Approval,
        PendingWrite::Park(
            PendingOwner::Primary,
            Pending::Approval {
                tool: parked.tool.clone(),
                summary: parked.summary.clone(),
                raw: parked.raw.clone(),
            },
        ),
        cur_mode,
    );
}

/// Park a non-YOLO permission request and, if it becomes the new FIFO head,
/// surface it. Dedups by id — a `permission.updated` frame can fire repeatedly
/// as its metadata streams in, and the same permission must not demand multiple
/// approvals or re-surface over a still-open earlier request.
fn park_permission(
    store: &SessionStore,
    session_id: &str,
    cur_mode: &mut SessionMode,
    pending: &mut std::collections::VecDeque<ParkedPermission>,
    parked: ParkedPermission,
) {
    if pending.iter().any(|p| p.id == parked.id) {
        return;
    }
    let was_empty = pending.is_empty();
    pending.push_back(parked);
    if was_empty {
        let head = pending.front().expect("just pushed");
        surface_permission(store, session_id, cur_mode, head);
    }
}

/// Take the FIFO head out for its answer: surface the next parked permission
/// (or return to Responding when the queue drains), and return the head so the
/// caller forwards the reply to the request the user actually saw. `card`: the
/// one that was answered, as far as the client said; nothing is for another
/// than the head.
fn resolve_permission(
    store: &SessionStore,
    session_id: &str,
    cur_mode: &mut SessionMode,
    pending: &mut std::collections::VecDeque<ParkedPermission>,
    card: Option<&str>,
) -> Option<ParkedPermission> {
    if card.is_some_and(|card| pending.front().is_none_or(|head| head.id != card)) {
        return None;
    }
    let head = pending.pop_front()?;
    match pending.front() {
        Some(next) => surface_permission(store, session_id, cur_mode, next),
        None => set_mode(
            store,
            session_id,
            SessionMode::Responding,
            PendingWrite::Resolve(PendingOwner::Primary),
            cur_mode,
        ),
    }
    Some(head)
}

/// Take in a permission `request`: in YOLO mode it is returned, to be allowed
/// at once, else it is put to the user. `own_session` asks when it does not
/// say who does.
fn take_permission(
    store: &SessionStore,
    session_id: &str,
    cur_mode: &mut SessionMode,
    pending: &mut std::collections::VecDeque<ParkedPermission>,
    yolo: bool,
    own_session: &str,
    request: AgentUpdate,
) -> Option<ParkedPermission> {
    let AgentUpdate::PermissionPending {
        id: Some(id),
        tool,
        summary,
        mut raw,
    } = request
    else {
        return None;
    };
    let session = raw["sessionID"].as_str().unwrap_or(own_session).to_owned();
    // Clients name the card they answer by it.
    if let Some(raw) = raw.as_object_mut() {
        raw.insert("pending_id".into(), id.as_str().into());
    }
    let parked = ParkedPermission {
        id,
        session,
        tool,
        summary,
        raw,
    };
    if yolo {
        return Some(parked);
    }
    park_permission(store, session_id, cur_mode, pending, parked);
    None
}

/// The permission `event` says was answered.
fn answered_permission(event: &Value) -> Option<&str> {
    let props = event
        .get("properties")
        .filter(|_| event["type"] == "permission.replied")?;
    ["requestID", "permissionID"]
        .iter()
        .find_map(|key| props.get(key)?.as_str())
}

/// A permission was answered in the terminal: its card goes. One answered
/// from its card is gone already.
fn settle_permission(
    store: &SessionStore,
    session_id: &str,
    cur_mode: &mut SessionMode,
    pending: &mut std::collections::VecDeque<ParkedPermission>,
    answered: &str,
) {
    match pending.iter().position(|p| p.id == answered) {
        Some(0) => {
            resolve_permission(store, session_id, cur_mode, pending, None);
        }
        Some(ix) => {
            pending.remove(ix);
        }
        None => {}
    }
}

/// What the chat says when OpenCode no longer has the conversation it is of.
const LOST_MEMORY: &str =
    "This is a new OpenCode conversation. The agent does not remember what was said before.";

/// The chat's source (`session::conversation::source`): the OpenCode session,
/// for one that goes on in it later, and the server process.
fn life_of(oc_id: &str, process: &str) -> String {
    format!("{oc_id}@{process}")
}

fn oc_of(life: &str) -> Option<&str> {
    life.split_once('@')
        .map(|(oc_id, _)| oc_id)
        .filter(|oc_id| !oc_id.is_empty())
}

/// `oc_id` when the server knows that session.
async fn still_there(client: &reqwest::Client, base: &str, oc_id: &str) -> Option<String> {
    let session = get(client, format!("{base}/session/{oc_id}")).await?;
    (session["id"] == oc_id).then(|| oc_id.to_owned())
}

async fn get(client: &reqwest::Client, url: String) -> Option<Value> {
    let response = client.get(&url).send().await;
    let response = response
        .and_then(reqwest::Response::error_for_status)
        .ok()?;
    response.json().await.ok()
}

/// How an OpenCode session stands as a driver joins it.
struct ServerNow {
    messages: Vec<Value>,
    busy: bool,
    /// Requests nobody has answered, of ours and of its subagents.
    permissions: Option<Vec<Value>>,
}

impl ServerNow {
    /// Best-effort: nothing for what the server will not say.
    async fn ask(client: &reqwest::Client, base: &str, oc_id: &str) -> Self {
        let (messages, status, permissions) = tokio::join!(
            get(client, format!("{base}/session/{oc_id}/message")),
            get(client, format!("{base}/session/status")),
            get(client, format!("{base}/permission")),
        );
        let list = |value: Option<Value>| match value {
            Some(Value::Array(list)) => Some(list),
            _ => None,
        };
        let kind = status.as_ref().map(|all| &all[oc_id]["type"]);
        Self {
            messages: list(messages).unwrap_or_default(),
            busy: kind.is_some_and(|kind| kind == "busy" || kind == "retry"),
            permissions: list(permissions),
        }
    }

    /// When its last turn ended (epoch ms), and what went wrong in it.
    fn turn_end(&self) -> Option<(i64, Option<AgentUpdate>)> {
        let last = &self.messages.last().filter(|_| !self.busy)?["info"];
        let at = last["time"]["completed"].as_i64();
        let at = at.filter(|_| last["role"] == "assistant")?;
        Some((at, failure(&last["error"])))
    }
}

/// Put what the chat missed into it, each at its own time.
fn take_in_missed(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    missed: Vec<taken::Missed>,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
) {
    // A whole conversation goes in as one, which also gives the decisions made
    // in it their places. Onto a chat, item by item: the first may go on with
    // the reply it ends in.
    let whole = !conv.has_conversation(session_id);
    let mut items = Vec::new();
    let mut message = None;
    let mut rest = Vec::new();
    for (update, at) in missed {
        match update {
            AgentUpdate::Busy => {}
            AgentUpdate::Message(id) => message = Some(id),
            // It shows on the session's row as well.
            AgentUpdate::Plan(_) | AgentUpdate::Error(_) => {
                conv.push(session_id, std::mem::take(&mut items));
                apply_updates(store, conv, session_id, vec![update], cur_mode, acc);
            }
            update => match conversation_item_at(&update, at) {
                Some(mut item) => {
                    if let ConversationItem::AssistantText { message_id, .. } = &mut item {
                        *message_id = message.take();
                    }
                    items.push(item);
                    if !whole {
                        conv.push(session_id, std::mem::take(&mut items));
                    }
                }
                None => rest.push(update),
            },
        }
    }
    conv.push(session_id, items);
    apply_updates(store, conv, session_id, rest, cur_mode, acc);
}

/// How long a server may take to start before it is given up.
const START_LIMIT: Duration = Duration::from_secs(120);

/// A server that answers, and the session the chat goes on in.
struct Joined {
    oc_id: String,
    is_new: bool,
    events: reqwest::Response,
}

/// Wait for the server, and find the session `earlier`, which OpenCode keeps
/// on disk, or make one. `running`: this server has that session.
async fn join(
    client: &reqwest::Client,
    base: &str,
    earlier: Option<&str>,
    running: bool,
) -> anyhow::Result<Joined> {
    wait_healthy(client, base).await?;
    let earlier = match earlier {
        Some(oc_id) if running => Some(oc_id.to_owned()),
        Some(oc_id) => still_there(client, base, oc_id).await,
        None => None,
    };
    let is_new = earlier.is_none();
    let oc_id = match earlier {
        Some(oc_id) => oc_id,
        None => {
            let resp = client
                .post(format!("{base}/session"))
                .json(&serde_json::json!({}))
                .send()
                .await?
                .error_for_status()?;
            let v: Value = resp.json().await?;
            v.get("id")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .context("its answer to a new session has no `id`")?
        }
    };
    let events = client
        .get(format!("{base}/event"))
        .send()
        .await?
        .error_for_status()?;
    Ok(Joined {
        oc_id,
        is_new,
        events,
    })
}

/// Messages that are not in the chat yet: the server may know of things said
/// before them that the chat lacks, and those come first.
#[derive(Default)]
struct Held(Vec<Message>);

impl Held {
    /// Put them there now, those that are not. Returns their ids.
    fn show(&mut self, conv: &ConversationStore, session_id: &str) -> Vec<String> {
        let left = std::mem::take(&mut self.0);
        show_left(conv, session_id, &left);
        left.into_iter().map(|message| message.id).collect()
    }
}

fn shown(message: Message) -> ConversationItem {
    ConversationItem::UserMessage {
        text: message.text,
        uuid: None,
        receipt_uuid: None,
        message_id: Some(message.id),
        timestamp: now_rfc3339(),
    }
}

/// Put the messages an earlier engine left unsent into the chat, if they are
/// not there.
fn show_left(conv: &ConversationStore, session_id: &str, left: &[Message]) {
    let held = Taken::in_chat(&conv.snapshot(session_id).unwrap_or_default().1);
    let lacking = left.iter().filter(|message| !held.has_message(&message.id));
    conv.push(session_id, lacking.cloned().map(shown).collect());
}

/// How many messages at the end of the chat the server knows nothing of: the
/// engine that sent them died doing so. `known`: those it has or will get.
fn lost_messages(
    conv: &ConversationStore,
    session_id: &str,
    known: impl Fn(&str) -> bool,
) -> usize {
    let items = conv.snapshot(session_id).unwrap_or_default().1;
    // What the turn before changed can land behind them.
    let said = items.iter().rev().filter(|item| item.linked().is_none());
    let last = said.map_while(|item| match item {
        ConversationItem::UserMessage { message_id, .. } => message_id.as_deref(),
        _ => None,
    });
    last.filter(|id| !known(id)).count()
}

#[allow(clippy::too_many_arguments)]
async fn run_session(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    cwd: &str,
    model: Option<String>,
    bin: &str,
    yolo: bool,
    facade: &Facade,
    // A server (and attach TUI) an earlier engine left under shims.
    mut reattached: Option<Reattached>,
) -> anyhow::Result<()> {
    let mut record = ServeRecord {
        cwd: cwd.to_string(),
        model: model.clone(),
        bin: bin.to_string(),
        yolo,
        facade: facade.clone(),
        port: reattached.as_ref().map_or(0, |r| r.port),
        oc_id: reattached.as_ref().and_then(|r| r.oc_id.clone()),
        unsent: Vec::new(),
        unread: 0,
        stint: String::new(),
        asked: Default::default(),
    };
    // Before the server is up, which takes seconds: what is sent meanwhile is
    // in the chat at once, and a stop ends the start.
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    store.register_managed_input(session_id, tx);
    let mut cur_mode = SessionMode::Input;
    // OpenCode's usage events are per-message/per-step, so fold them additively
    // (summing across the session) rather than by max, which would under-report.
    let mut acc = UsageAcc::new();
    acc.additive();
    let mut outbox = Outbox::default();

    let running = reattached.is_some();
    // At work when the last engine went, and so until the server says else.
    let was_working = store.get(session_id).is_some_and(|s| s.turn_continues);
    if running && was_working {
        note_user_send(store, session_id, &mut cur_mode);
    }
    // Permission ids awaiting a decision, FIFO: a queue (not one slot) so
    // concurrent permission requests don't drop each other and stall the agent.
    let mut pending_perms = std::collections::VecDeque::new();
    if let Some(asked) = reattached
        .as_mut()
        .filter(|_| !yolo)
        .map(|r| std::mem::take(&mut r.asked))
    {
        for parked in asked {
            park_permission(store, session_id, &mut cur_mode, &mut pending_perms, parked);
        }
    }
    let mut left = Vec::new();
    let mut left_by_the_last = false;
    let (mut replayed, mut shows_left) = (None, None);
    let mut attach = None;
    let mut starts_on = None;
    let mut child = match reattached {
        Some(r) => {
            left = r.unsent;
            left_by_the_last = r.server.stint_before() == Some(r.stint);
            // One that was still starting has nothing to replay, and no TUI.
            if record.oc_id.is_some() {
                attach = Some(r.attach);
                replayed = Some(r.replayed);
            } else {
                shows_left = Some(r.replayed);
            }
            r.server
        }
        None => match start_serve(session_id, &mut record).await {
            Ok((child, port)) => {
                starts_on = Some(port);
                child
            }
            Err(error) => {
                super::failed_to_start(store, conv, session_id, "OpenCode", &error, rx).await;
                return Err(error);
            }
        },
    };
    let port = record.port;
    record.stint = child.stint();
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();

    // The chat is of the session it was of until the server says which it is.
    let earlier = record
        .oc_id
        .clone()
        .or_else(|| oc_of(&conv.source_life(session_id)?).map(str::to_owned));
    let life = child.life();
    let starting = life_of(earlier.as_deref().unwrap_or_default(), &life);
    let conv = &conv.from_source(session_id, &starting);
    // Its server tells nothing twice, as what it says is known by its ids.
    conv.caught_up();
    let had_messages = conv.had_messages();
    let mut held = Held(left.clone());
    if earlier.is_none() {
        held.show(conv, session_id);
    }
    if left_by_the_last {
        for message in left {
            outbox.put(message);
            note_user_send(store, session_id, &mut cur_mode);
        }
    } else if let Some(notice) = super::never_got("OpenCode", left.len()) {
        held.show(conv, session_id);
        super::say(conv, session_id, notice);
        child.update_record(session_id, &record);
    }
    // The chat has what this engine was left.
    drop(shows_left);

    // Route approval decisions from the HTTP API to us.
    let (dtx, mut drx) = mpsc::unbounded_channel::<crate::session::ManagedDecision>();
    // Structural interrupt (POST /sessions/:id/signal SIGINT): OpenCode's
    // server has a native turn abort (`POST /session/:id/abort`) that stops the
    // running turn while keeping the session alive: same semantics as codex's
    // `turn/interrupt`. Without this channel the signal falls through to a
    // Ctrl-C byte into the attach-TUI PTY (a mirror, and absent entirely when
    // the attach failed), so clients with no PTY (mobile remote, the inbox,
    // wks-tui) couldn't stop a runaway turn at all.
    let (itx, mut irx) = mpsc::unbounded_channel::<()>();
    let answers = || {
        store.register_managed_decision(session_id, dtx.clone());
        store.register_managed_interrupt(session_id, itx.clone());
    };
    // One that runs on has a turn to stop, however late it answers.
    if record.oc_id.is_some() {
        answers();
    }

    // The first message shown before the chat had all that was said earlier.
    let mut ahead = None;
    let mut stopped = false;
    let joined = {
        let running = record.oc_id.clone();
        let joining = async {
            let joined = join(&client, &base, earlier.as_deref(), running.is_some()).await?;
            // What the chat missed, asked for now that the stream tells the
            // rest.
            let now = match joined.is_new {
                true => None,
                false => Some(ServerNow::ask(&client, &base, &joined.oc_id).await),
            };
            anyhow::Ok((joined, now))
        };
        let slow = tokio::time::sleep(super::SLOW_START);
        tokio::pin!(joining, slow);
        let mut is_slow = false;
        loop {
            record.keep(session_id, &child, &outbox, &pending_perms);
            tokio::select! {
                joined = &mut joining => break joined.map(Some),
                () = child.exited() => break Err(anyhow::anyhow!("it stopped")),
                () = &mut slow, if !is_slow => {
                    is_slow = true;
                    ahead = ahead.or(held.show(conv, session_id).into_iter().next());
                    super::say(conv, session_id, super::still_starting("OpenCode"));
                }
                msg = rx.recv() => match msg {
                    Some(text) => {
                        held.0.push(outbox.take_in(text));
                        // On the record first: one that is shown is not lost.
                        record.keep(session_id, &child, &outbox, &pending_perms);
                        // One that runs had time to say what the chat missed
                        // before any client was answered.
                        if earlier.is_none() || running.is_some() || is_slow {
                            ahead = ahead.or(held.show(conv, session_id).into_iter().next());
                        }
                        note_user_send(store, session_id, &mut cur_mode);
                    }
                    None => break Ok(None), // managed input dropped → session terminated
                },
                Some(decision) = drx.recv() => {
                    let card = decision.request_id.as_deref();
                    if let Some(asked) = resolve_permission(store, session_id, &mut cur_mode, &mut pending_perms, card) {
                        reply_permission(&client, &base, &asked, decision.approve);
                    }
                }
                Some(()) = irx.recv() => {
                    if let Some(oc_id) = &running {
                        abort(&client, &base, oc_id);
                    }
                    ahead = ahead.or(held.show(conv, session_id).into_iter().next());
                    stopped = true;
                    drop_waiting(conv, session_id, &mut outbox);
                }
            }
        }
    };
    drop(starts_on);
    let (
        Joined {
            oc_id,
            is_new,
            events,
        },
        now,
    ) = match joined {
        Ok(Some(joined)) => joined,
        ended => {
            held.show(conv, session_id);
            if let Err(error) = &ended {
                super::unless_leaving().await;
                let why = AgentUpdate::Error(format!("OpenCode did not start: {error:#}"));
                apply_updates(store, conv, session_id, vec![why], &mut cur_mode, &mut acc);
            }
            for text in super::left_in(&mut rx) {
                conv.push(session_id, vec![shown(outbox.take_in(text))]);
            }
            leave_unread(conv, session_id, &outbox);
            super::save_chat(conv, session_id).await;
            store.said_last_words(session_id);
            child.stop();
            return ended.map(|_| ());
        }
    };
    // What a later engine needs to talk to this server again.
    if record.oc_id.as_ref() != Some(&oc_id) {
        record.oc_id = Some(oc_id.clone());
        child.update_record(session_id, &record);
    }
    let conv = &conv.from_source(session_id, &life_of(&oc_id, &life));
    conv.caught_up();
    if is_new {
        held.show(conv, session_id);
        if had_messages {
            super::say(conv, session_id, LOST_MEMORY.into());
        }
    }

    answers();
    // Live model switch (POST /sessions/:id/model): OpenCode applies the model
    // per message, so we hold the current selection here and stamp it on each
    // turn — a switch just updates it (and best-effort sets it session-wide so
    // the attached TUI agrees). The switched model takes effect on the next turn.
    let mut model = model;
    let (mtx, mut mrx) = mpsc::unbounded_channel::<ModelSwitch>();
    store.register_managed_model_switch(session_id, mtx);
    // Approval policy, live-switchable via `/permission-mode`: the adapter
    // mediates every permission event on the `/event` stream, so flipping this
    // flag changes whether the next request auto-approves without touching the
    // session. `opencode serve` always emits the events (we never spawn it in a
    // bypass mode), so yolo→ask works too — spawned_yolo is always false.
    let yolo_live = Arc::new(AtomicBool::new(yolo));
    store.register_managed_yolo(session_id, yolo_live.clone(), false);

    // Hybrid Term view: run the native OpenCode TUI attached to this same serve
    // + session in a PTY, so the renderer's terminal surface mirrors the GUI
    // (structured /event adapter) live — two views of one session. Best-effort:
    // if it can't start, the GUI still works and the Term is just empty.
    let attach_argv = vec![
        bin.to_string(),
        "attach".to_string(),
        base.clone(),
        "--session".to_string(),
        oc_id.clone(),
    ];
    let attach_record = child.is_shim().then(|| crate::agent_shim::EngineRecord {
        session_id: session_id.to_string(),
        provider: SHIM_PROVIDER.into(),
        transport: SHIM_ATTACH.into(),
        config: Value::Null,
    });
    let attach_pty = AttachGuard(match attach {
        // Reattached: the surviving TUI (if any) goes back into the pane.
        Some(attach) => attach.and_then(|(handle, replay)| {
            super::wire_attach_pty(store, session_id, handle.clone(), None, replay)
                .map_err(|err| tracing::warn!(?err, session = %session_id, "opencode attach TUI not rewired"))
                .ok()
                .map(|()| handle)
        }),
        // No env: opencode is not a profile harness (PROFILE_CAPS lists
        // claude/codex/copilot only), so there is no config root to point.
        None => match super::spawn_attach_pty_with(
            store,
            session_id,
            &attach_argv,
            cwd,
            &std::collections::HashMap::new(),
            None,
            attach_record.as_ref(),
        ) {
            Ok(h) => Some(h),
            Err(err) => {
                tracing::warn!(?err, session = %session_id, "opencode attach TUI failed; Term view unavailable");
                None
            }
        },
    });

    let mut stream = events.bytes_stream();
    let mut buf: Vec<u8> = Vec::new();
    let mut taken = Taken::in_chat(&conv.snapshot(session_id).unwrap_or_default().1);
    // Role instructions to prepend to the first turn only (supervisors).
    let mut pending_instructions: Option<String> = facade.instructions.clone();
    // How the sending of a message ended, as far as that is known.
    let (sent_tx, mut sent_rx) = mpsc::unbounded_channel::<(String, Result<(), String>)>();

    let mut works = false;
    if let Some(now) = now {
        if now.messages.iter().any(|m| m["info"]["role"] == "user") {
            pending_instructions = None;
        }
        if replayed.is_some() {
            let has = |id: &str| now.messages.iter().any(|m| m["info"]["id"] == id);
            let waits = |id: &str| outbox.waiting().iter().any(|m| m.id == id);
            let lost = lost_messages(conv, session_id, |id| has(id) || waits(id));
            if let Some(notice) = super::may_not_have_got("OpenCode", lost) {
                super::say(conv, session_id, notice);
            }
        }
        outbox.heard_all(&now.messages, running);
        // A turn that ended while nobody listened.
        let ended = now.turn_end().filter(|(at, _)| {
            replayed.is_some() && outbox.waiting().is_empty() && !store.knows_end(session_id, *at)
        });
        let past = ended.as_ref().map(|(at, _)| {
            let past = store.reading_back(session_id);
            past.happened_at(*at);
            let begun = vec![AgentUpdate::Busy];
            apply_updates(store, conv, session_id, begun, &mut cur_mode, &mut acc);
            past
        });
        let missed = taken.missed(&now.messages, now.busy);
        let nothing = missed.is_empty();
        let take_in = || take_in_missed(store, conv, session_id, missed, &mut cur_mode, &mut acc);
        match ahead.as_deref().filter(|_| !nothing) {
            Some(first) => conv.before_message(session_id, first, take_in),
            None => take_in(),
        }
        if let Some((_, how)) = ended {
            match how {
                Some(AgentUpdate::Error(why)) => store.note_turn_fault(session_id, Some(&why)),
                Some(_) => store.note_stop_asked(session_id),
                None => {}
            }
            let over = vec![AgentUpdate::Idle];
            apply_updates(store, conv, session_id, over, &mut cur_mode, &mut acc);
        }
        drop(past);
        for id in held.show(conv, session_id) {
            taken.sent(&id);
        }
        works = now.busy;
        if works && stopped {
            // One that hung can have lost the first.
            abort(&client, &base, &oc_id);
        }
        if now.busy {
            set_mode(
                store,
                session_id,
                SessionMode::Responding,
                PendingWrite::Keep,
                &mut cur_mode,
            );
        }
        if let Some(asked) = &now.permissions {
            let open = |id: &str| asked.iter().any(|request| request["id"] == id);
            let over = pending_perms.iter().filter(|parked| !open(&parked.id));
            for id in over.map(|p| p.id.clone()).collect::<Vec<_>>() {
                settle_permission(store, session_id, &mut cur_mode, &mut pending_perms, &id);
            }
        }
        for request in now.permissions.unwrap_or_default() {
            let asked = serde_json::json!({ "type": "permission.asked", "properties": request });
            for request in translate(&asked) {
                let yolo = yolo_live.load(Ordering::Relaxed);
                let allow = take_permission(
                    store,
                    session_id,
                    &mut cur_mode,
                    &mut pending_perms,
                    yolo,
                    &oc_id,
                    request,
                );
                if let Some(asked) = allow {
                    reply_permission(&client, &base, &asked, true);
                }
            }
        }
    }
    if running && (was_working || stopped) && !works && outbox.waiting().is_empty() {
        let over = vec![AgentUpdate::Idle];
        apply_updates(store, conv, session_id, over, &mut cur_mode, &mut acc);
    }
    if let Some(replayed) = replayed {
        let _ = replayed.send(());
    }
    let mut children = Children::new(session_id, &oc_id);
    if !is_new {
        children.catch_up(&client, &base);
    }

    ahead.take_if(|_| !taken.awaits_an_end());
    let mut turns = super::yielding::Yielding::new();
    loop {
        turns.let_others().await;
        let next = outbox.next();
        // Off the record first: what is on it was never sent.
        record.keep(session_id, &child, &outbox, &pending_perms);
        if let Some(Message { id, text }) = next {
            // The role instructions go out once, and not into the chat.
            let text = match pending_instructions.take() {
                Some(instr) => format!("{instr}\n\n{text}"),
                None => text,
            };
            let mut body = serde_json::json!({ "messageID": id, "parts": [ { "type": "text", "text": text } ] });
            if let Some(m) = model.as_deref().and_then(model_ref) {
                body["model"] = m;
            }
            let post = client.post(format!("{base}/session/{oc_id}/message"));
            let sent_tx = sent_tx.clone();
            tokio::spawn(async move {
                // The server answers once the turn is over.
                let _ = sent_tx.send((id, post_message(post.json(&body)).await));
            });
        }
        tokio::select! {
            chunk = stream.next() => match chunk {
                Some(Ok(bytes)) => {
                    buf.extend_from_slice(&bytes);
                    while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                        let line: Vec<u8> = buf.drain(..=pos).collect();
                        let s = String::from_utf8_lossy(&line);
                        let s = s.trim_end_matches(['\r', '\n']);
                        let Some(data) = s.strip_prefix("data:") else { continue };
                        let data = data.trim();
                        if data.is_empty() { continue; }
                        let Ok(value) = serde_json::from_str::<Value>(data) else { continue };
                        let mut updates = match event_session_id(&value) {
                            Some(theirs) if theirs != oc_id => {
                                children.event(conv, &value, theirs).await
                            }
                            _ => {
                                if value["type"] == "message.updated" {
                                    outbox.heard_of(&value["properties"]["info"]);
                                }
                                taken.event(&value)
                            }
                        };
                        // The end of what was being written back then.
                        let late = ahead.take_if(|_| !taken.awaits_an_end());
                        if let Some(answered) = answered_permission(&value) {
                            settle_permission(store, session_id, &mut cur_mode, &mut pending_perms, answered);
                        }
                        if updates.is_empty() { continue; }
                        // A permission request never reaches apply_updates, which
                        // would clobber the store's single pending slot with
                        // whatever arrived most recently, desyncing the displayed
                        // card from the FIFO head a decision answers.
                        if let Some(idx) = updates.iter().position(|u| matches!(u, AgentUpdate::PermissionPending { .. })) {
                            let yolo = yolo_live.load(Ordering::Relaxed);
                            let request = updates.remove(idx);
                            if let Some(asked) = take_permission(store, session_id, &mut cur_mode, &mut pending_perms, yolo, &oc_id, request) {
                                reply_permission(&client, &base, &asked, true);
                            }
                        }
                        let show = || apply_updates(store, conv, session_id, updates, &mut cur_mode, &mut acc);
                        match late {
                            Some(first) => conv.before_message(session_id, &first, show),
                            None => show(),
                        }
                    }
                }
                Some(Err(err)) => {
                    super::unless_leaving().await;
                    tracing::warn!(?err, session = %session_id, "opencode event stream broke");
                    break;
                }
                None => {
                    super::unless_leaving().await;
                    break;
                }
            },
            msg = rx.recv() => match msg {
                Some(text) => {
                    let message = outbox.take_in(text);
                    taken.sent(&message.id);
                    conv.push(session_id, vec![shown(message)]);
                    note_user_send(store, session_id, &mut cur_mode);
                }
                None => break, // managed input dropped → session terminated
            },
            Some((id, result)) = sent_rx.recv() => {
                // A turn that failed after the server had it says so itself.
                if let (true, Err(why)) = (outbox.give_up(&id), result) {
                    outbox.told(&id);
                    let what = super::last_messages(1);
                    let why = format!("OpenCode may not have got {what}: {why}");
                    let updates = vec![AgentUpdate::Error(why), AgentUpdate::Idle];
                    apply_updates(store, conv, session_id, updates, &mut cur_mode, &mut acc);
                }
            }
            decision = drx.recv() => match decision {
                Some(crate::session::ManagedDecision { approve, request_id, .. }) => {
                    // Answer the FIFO head (the card the user saw); resolve_permission
                    // re-surfaces the next queued request or returns to Responding
                    // when the queue drains.
                    let card = request_id.as_deref();
                    if let Some(asked) = resolve_permission(store, session_id, &mut cur_mode, &mut pending_perms, card) {
                        reply_permission(&client, &base, &asked, approve);
                    }
                }
                None => break,
            },
            intr = irx.recv() => match intr {
                Some(()) => {
                    abort(&client, &base, &oc_id);
                    drop_waiting(conv, session_id, &mut outbox);
                }
                None => break,
            },
            switch = mrx.recv() => match switch {
                Some(sw) => {
                    // OpenCode has no reasoning-effort knob (effort is ignored);
                    // only the model moves. Update what the next turn stamps, set
                    // it session-wide for the TUI, and reflect it on the status
                    // line now so the pill doesn't wait for the next turn's usage.
                    if let Some(m) = sw.model {
                        set_session_model(&client, &base, &oc_id, &m);
                        apply_updates(
                            store, conv, session_id,
                            vec![AgentUpdate::Usage {
                                model: Some(m.clone()),
                                input_tokens: None,
                                output_tokens: None,
                                cached_input_tokens: None,
                                cost_usd: None,
                                context_tokens: None,
                                context_window: None,
                            }],
                            &mut cur_mode, &mut acc,
                        );
                        model = Some(m);
                    }
                }
                None => break,
            },
            found = children.found() => {
                let rows = children.take_in(conv, found).await;
                apply_updates(store, conv, session_id, rows, &mut cur_mode, &mut acc);
            }
            () = child.exited() => {
                tracing::info!(session = %session_id, "opencode serve exited");
                break;
            }
        }
    }

    for text in super::left_in(&mut rx) {
        conv.push(session_id, vec![shown(outbox.take_in(text))]);
    }
    leave_unread(conv, session_id, &outbox);
    // Before the server goes, which has it too.
    super::save_chat(conv, session_id).await;
    store.said_last_words(session_id);
    child.stop();
    attach_pty.kill();
    Ok(())
}

/// A stop is meant for what waits to be sent, too.
fn drop_waiting(conv: &ConversationStore, session_id: &str, outbox: &mut Outbox) {
    if let Some(notice) = super::never_got("OpenCode", outbox.drop_waiting()) {
        super::say(conv, session_id, notice);
    }
}

/// The server goes with messages the agent has not begun to answer.
fn leave_unread(conv: &ConversationStore, session_id: &str, outbox: &Outbox) {
    if let Some(notice) = super::stopped_before("OpenCode", outbox.unread()) {
        super::say(conv, session_id, notice);
    }
}

/// `Err` says why the server did not do what it was asked.
async fn post_message(request: reqwest::RequestBuilder) -> Result<(), String> {
    let response = request.send().await.map_err(|err| {
        tracing::warn!(?err, "opencode message POST failed");
        "it did not answer".to_owned()
    })?;
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let said = response.text().await.unwrap_or_default();
    tracing::warn!(%status, %said, "opencode message POST refused");
    let said: String = said.chars().take(300).collect();
    Err(format!("{status} {said}").trim_end().to_owned())
}

/// `EngineRecord::provider` of a shimmed OpenCode process, and the
/// transports of its server and the attach TUI.
const SHIM_PROVIDER: &str = "opencode";
const SHIM_SERVE: &str = "serve";
const SHIM_ATTACH: &str = "attach";

/// What a later engine needs to talk to a shimmed `opencode serve` again.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct ServeRecord {
    cwd: String,
    model: Option<String>,
    bin: String,
    yolo: bool,
    facade: Facade,
    port: u16,
    /// OpenCode's own session id, once created.
    oc_id: Option<String>,
    /// Messages in the chat that were never sent, and when that was so
    /// ([`crate::agent_shim::AgentProcess::stint`]).
    #[serde(default)]
    unsent: Vec<Message>,
    /// How many the agent had not begun to answer, with those.
    #[serde(default)]
    unread: usize,
    #[serde(default)]
    stint: String,
    /// The permissions nobody has answered.
    #[serde(default)]
    asked: std::collections::VecDeque<ParkedPermission>,
}

impl ServeRecord {
    fn engine(&self, session_id: &str, transport: &str) -> crate::agent_shim::EngineRecord {
        crate::agent_shim::EngineRecord {
            session_id: session_id.to_string(),
            provider: SHIM_PROVIDER.into(),
            transport: transport.into(),
            config: serde_json::to_value(self).unwrap_or_default(),
        }
    }

    /// Record what waits to be sent or answered, if that has changed.
    fn keep(
        &mut self,
        session_id: &str,
        server: &Serve,
        outbox: &Outbox,
        asked: &std::collections::VecDeque<ParkedPermission>,
    ) {
        if self.unread != outbox.unread()
            || !outbox.waiting().iter().eq(&self.unsent)
            || self.asked != *asked
        {
            self.asked = asked.clone();
            self.unread = outbox.unread();
            self.unsent = outbox.waiting().iter().cloned().collect();
            server.update_record(session_id, self);
        }
    }
}

/// `opencode serve`: started here, or kept by an agent shim.
enum Serve {
    Local(tokio::process::Child, crate::tied_child::Tie),
    Shim {
        process: crate::agent_shim::shim::ShimProcess,
        // Held open; the server's output is drained.
        _stdin: Box<dyn tokio::io::AsyncWrite + Send + Unpin>,
    },
}

impl Serve {
    fn shim(mut process: crate::agent_shim::shim::ShimProcess) -> Option<Self> {
        let io = process.take_io()?;
        let mut stdout = io.stdout;
        tokio::spawn(async move {
            let _ = tokio::io::copy(&mut stdout, &mut tokio::io::sink()).await;
        });
        if let Some(mut stderr) = io.stderr {
            tokio::spawn(async move {
                let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
            });
        }
        Some(Serve::Shim {
            process,
            _stdin: io.stdin,
        })
    }

    fn is_shim(&self) -> bool {
        !matches!(self, Serve::Local(..))
    }

    fn update_record(&self, session_id: &str, record: &ServeRecord) {
        if let Serve::Shim { process, .. } = self {
            process.update_record(&record.engine(session_id, SHIM_SERVE));
        }
    }

    /// See [`crate::agent_shim::AgentProcess::life`].
    fn life(&self) -> String {
        match self {
            Serve::Local(..) => uuid::Uuid::new_v4().to_string(),
            Serve::Shim { process, .. } => process.life(),
        }
    }

    /// See [`crate::agent_shim::AgentProcess::stint`].
    fn stint(&self) -> String {
        match self {
            Serve::Local(..) => String::new(),
            Serve::Shim { process, .. } => process.stint(),
        }
    }

    /// See [`crate::agent_shim::AgentProcess::stint_before`].
    fn stint_before(&self) -> Option<String> {
        match self {
            Serve::Local(..) => None,
            Serve::Shim { process, .. } => process.stint_before(),
        }
    }

    async fn exited(&mut self) {
        match self {
            Serve::Local(child, _) => {
                let _ = child.wait().await;
            }
            Serve::Shim { process, .. } => process.exited().await,
        }
    }

    fn stop(&mut self) {
        match self {
            Serve::Local(child, _) => {
                let _ = child.start_kill();
            }
            Serve::Shim { process, .. } => process.release(),
        }
    }
}

/// An `opencode serve` an earlier engine left under a shim, reconnected.
struct Reattached {
    server: Serve,
    port: u16,
    /// `None` when that engine did not get as far.
    oc_id: Option<String>,
    /// See [`ServeRecord::unsent`].
    unsent: Vec<Message>,
    stint: String,
    /// See [`ServeRecord::asked`].
    asked: std::collections::VecDeque<ParkedPermission>,
    /// The attach TUI and the end of its earlier output, if it survived.
    attach: Option<(Arc<pty::PtyHandle>, Vec<u8>)>,
    /// Told once the chat has what was said meanwhile.
    replayed: tokio::sync::oneshot::Sender<()>,
}

/// Write the MCP registrations and start `opencode serve` on a free port:
/// under an agent shim when shims are on (its record carries the port).
/// The port is to be kept until the server listens.
async fn start_serve(session_id: &str, record: &mut ServeRecord) -> anyhow::Result<(Serve, Port)> {
    let (cwd, bin, facade) = (
        record.cwd.clone(),
        record.bin.clone(),
        record.facade.clone(),
    );
    let (cwd, bin, facade) = (cwd.as_str(), bin.as_str(), &facade);
    // Register workspacer's remote MCP servers before `opencode serve` boots
    // (it only reads opencode.json at startup): the supervisor facade when this
    // session has one, and the AskUserQuestion endpoint for every session —
    // structured questions are baseline parity, not a supervisor feature. Note
    // the seam persists a per-session URL into the project's opencode.json;
    // the next session in this cwd overwrites it, but a stale entry outlives
    // the session (harmless: the daemon 404s an unknown session id).
    let mut mcp_servers: Vec<(&str, Value)> = Vec::new();
    if let Some(mcp_url) = &facade.mcp_url {
        mcp_servers.push((
            "workspacer",
            serde_json::json!({
                "type": "remote",
                "url": mcp_url,
                "enabled": true,
                "timeout": workspacer_kernel::AGENT_TOOL_SECONDS * 1000,
            }),
        ));
    }
    if let Some(entry) = ask_mcp_entry(session_id) {
        mcp_servers.push(("workspacer_ask", entry));
    }
    if !mcp_servers.is_empty() {
        write_opencode_mcp(cwd, &mcp_servers);
    }

    // Each managed session gets its own `opencode serve`.
    let port = Port::pick().context("reserving a port for opencode serve")?;

    let mut command = Command::new(bin);
    command
        .arg("serve")
        .arg("--hostname")
        .arg("127.0.0.1")
        .arg("--port")
        .arg(port.number.to_string())
        .current_dir(cwd)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .scrub_host_authority()
        .no_console_window();
    record.port = port.number;
    if let Some(process) =
        crate::agent_shim::spawn_shimmed(&command, &record.engine(session_id, SHIM_SERVE)).await
    {
        if let Some(server) = Serve::shim(process) {
            return Ok((server, port));
        }
    }
    let (child, tie) = crate::tied_child::spawn(&mut command)
        .with_context(|| format!("spawning `{bin} serve`"))?;
    if let Some(pid) = child.id() {
        crate::session_load::note_agent(session_id, pid);
    }
    Ok((Serve::Local(child, tie), port))
}

/// Reattach a shimmed `opencode serve` (and the attach TUI beside it, if it
/// survived). The receiver resolves once the session is live again.
pub fn reattach_session(
    store: SessionStore,
    conv: ConversationStore,
    found: crate::agent_shim::Found,
    attach: Option<crate::agent_shim::Found>,
) -> tokio::sync::oneshot::Receiver<()> {
    let (replayed, done) = tokio::sync::oneshot::channel();
    let record: ServeRecord = match serde_json::from_value(found.record.config.clone()) {
        Ok(record) => record,
        Err(error) => {
            tracing::warn!(dir = %found.dir.display(), %error, "agent shim record unreadable; leaving it");
            return done;
        }
    };
    let session_id = found.record.session_id.clone();
    if found.dead {
        // OpenCode keeps what was said; what was not sent is only here.
        tokio::spawn(async move {
            // The chat may not know yet which session of OpenCode's it is of.
            let conv = match &record.oc_id {
                Some(oc_id) => conv.from_source(&session_id, &life_of(oc_id, &found.life())),
                None => conv,
            };
            conv.caught_up();
            show_left(&conv, &session_id, &record.unsent);
            let notice = if record.unread > record.unsent.len() {
                // It may have come to them without an engine.
                super::may_not_have_got("OpenCode", record.unread)
            } else {
                super::stopped_before("OpenCode", record.unsent.len())
            };
            if let Some(notice) = notice {
                super::say(&conv, &session_id, notice);
            }
            super::save_chat(&conv, &session_id).await;
            found.discard();
            conv.forget(&session_id);
            // Whoever reads these waits for that.
            drop(store);
        });
        return done;
    }
    tokio::spawn(async move {
        let generation = store.claim_generation(&session_id);
        store.register_managed(
            &session_id,
            &record.cwd,
            crate::session::state::Provider::OpenCode,
        );
        let result = async {
            let (agent, _) = crate::agent_shim::attach(&found).await?;
            let server = agent
                .into_shim()
                .and_then(Serve::shim)
                .context("not a usable shim")?;
            let attach = match &attach {
                Some(found) => match super::reattach_pty(found).await {
                    Ok(attach) => Some(attach),
                    Err(error) => {
                        tracing::warn!(session = %session_id, %error, "opencode attach TUI not reattached");
                        None
                    }
                },
                None => None,
            };
            Ok::<_, anyhow::Error>(Reattached {
                server,
                port: record.port,
                oc_id: record.oc_id.clone(),
                unsent: record.unsent.clone(),
                stint: record.stint.clone(),
                asked: record.asked.clone(),
                attach,
                replayed,
            })
        }
        .await;
        let result = match result {
            Ok(reattached) => {
                run_session(
                    &store,
                    &conv,
                    &session_id,
                    &record.cwd,
                    record.model.clone(),
                    &record.bin,
                    record.yolo,
                    &record.facade,
                    Some(reattached),
                )
                .await
            }
            Err(error) => Err(error),
        };
        if let Err(err) = result {
            tracing::warn!(?err, session = %session_id, "opencode reattach ended with error");
        }
        if store.deregister_managed(&session_id, generation) {
            conv.forget(&session_id);
        }
    });
    done
}

/// Kills an attached TUI when it goes out of scope.
///
/// `run_session` reaches the explicit teardown at its bottom only on the happy
/// path: the `/event` subscribe below is two `?`s, the stream loop has a third,
/// and any of them leaves the `opencode attach` child running with nobody left
/// to reap it — an orphan holding a PTY for the life of the daemon. A guard
/// cannot be walked past by a `?` that someone adds later.
struct AttachGuard(Option<Arc<pty::PtyHandle>>);

impl AttachGuard {
    /// The session ended: the TUI goes, shimmed or not.
    fn kill(mut self) {
        if let Some(handle) = self.0.take() {
            let _ = pty::signal_child(&handle, Signal::Sigkill);
        }
    }
}

impl Drop for AttachGuard {
    fn drop(&mut self) {
        // Dropped with the runtime while detaching: a shimmed TUI stays for
        // the next engine.
        if let Some(handle) = self
            .0
            .as_ref()
            .filter(|handle| !(handle.is_shim() && crate::agent_shim::detaching()))
        {
            let _ = pty::signal_child(handle, Signal::Sigkill);
        }
    }
}

/// Poll `/global/health` until the server answers, or we give up. A request it
/// takes while it is still starting can stay without an answer for good
/// (1.19.6), so none is waited for long.
async fn wait_healthy(client: &reqwest::Client, base: &str) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + START_LIMIT;
    while tokio::time::Instant::now() < deadline {
        let health = client.get(format!("{base}/global/health"));
        if let Ok(resp) = health.timeout(Duration::from_secs(1)).send().await {
            if resp.status().is_success() {
                return Ok(());
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    anyhow::bail!("it did not answer in time")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::state::PlanStatus;
    use serde_json::json;

    /// The agent of session "sid-oc-perms" asks for `command`.
    fn asks(
        store: &SessionStore,
        cur_mode: &mut SessionMode,
        pending: &mut std::collections::VecDeque<ParkedPermission>,
        id: &str,
        command: &str,
    ) {
        let request = AgentUpdate::PermissionPending {
            id: Some(id.into()),
            tool: Some("Bash".into()),
            summary: Some(command.into()),
            raw: json!({ "id": id }),
        };
        let sid = "sid-oc-perms";
        let allowed = take_permission(store, sid, cur_mode, pending, false, "ses_1", request);
        assert!(allowed.is_none());
    }

    #[test]
    fn an_answer_reaches_only_the_card_it_was_given_for() {
        let store = SessionStore::new();
        let sid = "sid-oc-perms";
        store.register_managed(sid, "/w", "opencode");
        let mut cur_mode = SessionMode::Responding;
        let mut pending = std::collections::VecDeque::new();
        asks(&store, &mut cur_mode, &mut pending, "perm_1", "rm -rf a");
        asks(&store, &mut cur_mode, &mut pending, "perm_2", "rm -rf b");
        let shown = || {
            let state = store.get(sid).unwrap();
            Some(state.pending()?.pending_id()?.to_owned())
        };
        assert_eq!(shown().as_deref(), Some("perm_1"));

        let mut answer = |card| {
            let asked = resolve_permission(&store, sid, &mut cur_mode, &mut pending, Some(card));
            asked.map(|asked| asked.id)
        };
        assert_eq!(answer("perm_1").as_deref(), Some("perm_1"));
        assert_eq!(shown().as_deref(), Some("perm_2"));
        assert_eq!(answer("perm_1"), None, "a second click on the first card");
        assert_eq!(shown().as_deref(), Some("perm_2"));
        assert_eq!(answer("perm_2").as_deref(), Some("perm_2"));
        assert_eq!(shown(), None);
    }

    #[test]
    fn a_subagents_request_is_answered_in_its_own_session() {
        let store = SessionStore::new();
        let sid = "sid-oc-perms";
        store.register_managed(sid, "/w", "opencode");
        let request = AgentUpdate::PermissionPending {
            id: Some("perm_1".into()),
            tool: None,
            summary: None,
            raw: json!({ "id": "perm_1", "sessionID": "ses_child" }),
        };
        let mut cur_mode = SessionMode::Responding;
        let mut pending = std::collections::VecDeque::new();
        take_permission(
            &store,
            sid,
            &mut cur_mode,
            &mut pending,
            false,
            "ses_1",
            request,
        );
        assert_eq!(cur_mode, SessionMode::Approval);
        assert_eq!(pending[0].session, "ses_child");
    }

    #[test]
    fn concurrent_permissions_answer_the_displayed_card_and_resurface_the_next() {
        // idx 18: two parallel `permission.updated` frames arrive before the
        // user answers (OpenCode parallel tool calls). The store must display the
        // FIFO *head* (perm_1), the user's decision must be forwarded to that same
        // head (never to whatever arrived most recently), and the next queued
        // permission (perm_2) must re-surface so it is never left unanswered.
        let store = SessionStore::new();
        let sid = "sid-oc-perms";
        store.register_managed(sid, "/w", "opencode");

        let mut cur_mode = SessionMode::Responding;
        let mut pending: std::collections::VecDeque<ParkedPermission> =
            std::collections::VecDeque::new();

        // First permission (perm_1) arrives → surfaced as the pending card.
        asks(&store, &mut cur_mode, &mut pending, "perm_1", "rm -rf a");
        // Second permission (perm_2) arrives while perm_1 is still open → it must
        // park behind perm_1, NOT overwrite the displayed card.
        asks(&store, &mut cur_mode, &mut pending, "perm_2", "rm -rf b");

        let state = store.get(sid).expect("session state");
        assert_eq!(state.mode, SessionMode::Approval);
        match state.pending() {
            Some(Pending::Approval { ref summary, .. }) => assert_eq!(
                summary.as_deref(),
                Some("rm -rf a"),
                "displayed card must be the FIFO head (perm_1), not the newest arrival"
            ),
            other => panic!("expected Pending::Approval, got {other:?}"),
        }

        // The user answers the card they saw. The decision must resolve perm_1
        // (the head), then re-surface perm_2.
        let replied = resolve_permission(&store, sid, &mut cur_mode, &mut pending, None);
        assert_eq!(
            replied.map(|asked| asked.id).as_deref(),
            Some("perm_1"),
            "the answer must go to the displayed head, not the newest permission"
        );

        // perm_2 must now be the surfaced card, still awaiting an answer.
        assert_eq!(pending.len(), 1);
        let state = store.get(sid).expect("session state");
        assert_eq!(
            state.mode,
            SessionMode::Approval,
            "the queued permission must re-surface, not be dropped"
        );
        match state.pending() {
            Some(Pending::Approval { ref summary, .. }) => {
                assert_eq!(summary.as_deref(), Some("rm -rf b"))
            }
            other => panic!("expected Pending::Approval for perm_2, got {other:?}"),
        }

        // Answering perm_2 drains the queue → back to Responding.
        let replied = resolve_permission(&store, sid, &mut cur_mode, &mut pending, None);
        assert_eq!(replied.map(|p| p.id).as_deref(), Some("perm_2"));
        assert!(pending.is_empty());
        assert_eq!(store.get(sid).unwrap().mode, SessionMode::Responding);
    }

    #[test]
    fn idle_maps_to_idle() {
        let ev = json!({ "type": "session.idle", "properties": { "sessionID": "s1" } });
        assert_eq!(translate(&ev), vec![AgentUpdate::Idle]);
    }

    #[test]
    fn error_extracts_message() {
        let ev =
            json!({ "type": "session.error", "properties": { "error": { "message": "boom" } } });
        assert_eq!(translate(&ev), vec![AgentUpdate::Error("boom".into())]);
    }

    #[test]
    fn permission_pending_pulls_tool_and_command() {
        let props = json!({
            "id": "perm_1",
            "type": "bash",
            "title": "Bash",
            "metadata": { "command": "rm -rf build" }
        });
        let ev = json!({
            "type": "permission.updated",
            "properties": props.clone(),
        });
        assert_eq!(
            translate(&ev),
            vec![AgentUpdate::PermissionPending {
                id: Some("perm_1".into()),
                tool: Some("Bash".into()),
                summary: Some("rm -rf build".into()),
                raw: props,
            }]
        );
    }

    #[test]
    fn a_permission_asked_as_opencode_1_19_asks_it_shows_the_command() {
        let props = json!({
            "id": "per_1",
            "sessionID": "ses_1",
            "permission": "bash",
            "patterns": ["rm -rf build"],
            "metadata": { "command": "rm -rf build", "description": "Remove the build" },
            "always": ["rm *"],
            "tool": { "messageID": "msg_2", "callID": "call_0" }
        });
        let asked = json!({ "type": "permission.asked", "properties": props.clone() });
        assert_eq!(
            translate(&asked),
            vec![AgentUpdate::PermissionPending {
                id: Some("per_1".into()),
                tool: Some("bash".into()),
                summary: Some("rm -rf build".into()),
                raw: props,
            }]
        );
    }

    #[test]
    fn permission_replied_does_not_resurface_pending() {
        // OpenCode emits `permission.replied` once a permission has been
        // *resolved* (answered in the Term, or our own reply echoed back on the
        // /event stream). It must NOT translate to a fresh PermissionPending, or
        // an already-answered permission re-opens as a new Approval card and
        // wedges the session in Approval mode.
        let props = json!({
            "id": "perm_1",
            "type": "bash",
            "title": "Bash",
            "metadata": { "command": "rm -rf build" }
        });
        let ev = json!({
            "type": "permission.replied",
            "properties": props,
        });
        assert_eq!(translate(&ev), vec![]);
    }

    #[test]
    fn text_part_is_busy_plus_assistant_text() {
        let ev = json!({
            "type": "message.part.updated",
            "properties": { "part": { "type": "text", "text": "Hello" } }
        });
        assert_eq!(
            translate(&ev),
            vec![
                AgentUpdate::Busy,
                AgentUpdate::AssistantText("Hello".into())
            ]
        );
    }

    #[test]
    fn text_part_prefers_delta_over_full_text() {
        let ev = json!({
            "type": "message.part.updated",
            "properties": { "part": { "type": "text", "text": "Hello world", "delta": " world" } }
        });
        assert_eq!(
            translate(&ev),
            vec![
                AgentUpdate::Busy,
                AgentUpdate::AssistantText(" world".into())
            ]
        );
    }

    #[test]
    fn user_role_text_maps_to_user_text() {
        let ev = json!({
            "type": "message.part.updated",
            "properties": { "part": { "type": "text", "text": "hi", "role": "user" } }
        });
        assert_eq!(
            translate(&ev),
            vec![AgentUpdate::Busy, AgentUpdate::UserText("hi".into())]
        );
    }

    #[test]
    fn tool_part_maps_to_tool_use() {
        let ev = json!({
            "type": "message.part.updated",
            "properties": { "part": {
                "type": "tool", "tool": "bash", "callID": "c1",
                "state": { "input": { "command": "ls" } }
            } }
        });
        assert_eq!(
            translate(&ev),
            vec![
                AgentUpdate::Busy,
                AgentUpdate::ToolUse {
                    id: "c1".into(),
                    name: "bash".into(),
                    input: json!({ "command": "ls" }),
                }
            ]
        );
    }

    #[test]
    fn step_finish_part_yields_usage() {
        let ev = json!({
            "type": "message.part.updated",
            "properties": { "part": {
                "type": "step-finish",
                "tokens": { "input": 1200, "output": 340 },
                "cost": 0.0123,
                "modelID": "claude-sonnet-4"
            } }
        });
        assert_eq!(
            translate(&ev),
            vec![
                AgentUpdate::Busy,
                AgentUpdate::Usage {
                    model: Some("claude-sonnet-4".into()),
                    input_tokens: Some(1200),
                    output_tokens: Some(340),
                    cached_input_tokens: None,
                    cost_usd: Some(0.0123),
                    context_tokens: Some(1540),
                    context_window: None,
                }
            ]
        );
    }

    #[test]
    fn message_info_usage_is_extracted() {
        let ev = json!({
            "type": "message.updated",
            "properties": { "info": {
                "role": "assistant",
                "tokens": { "input": 50, "output": 9 },
                "cost": 0.001
            } }
        });
        assert_eq!(
            translate(&ev),
            vec![
                AgentUpdate::Busy,
                AgentUpdate::Usage {
                    model: None,
                    input_tokens: Some(50),
                    output_tokens: Some(9),
                    cached_input_tokens: None,
                    cost_usd: Some(0.001),
                    context_tokens: Some(59),
                    context_window: None,
                }
            ]
        );
    }

    #[test]
    fn unknown_event_is_ignored() {
        let ev = json!({ "type": "installation.updated", "properties": {} });
        assert!(translate(&ev).is_empty());
        let ev2 = json!({ "type": "lsp.diagnostics", "properties": { "anything": 1 } });
        assert!(translate(&ev2).is_empty());
    }

    #[test]
    fn malformed_event_does_not_panic() {
        assert!(translate(&json!({})).is_empty());
        assert_eq!(
            translate(&json!({ "type": "message.part.updated" })),
            vec![AgentUpdate::Busy]
        );
        assert!(translate(&Value::Null).is_empty());
    }

    #[test]
    fn write_opencode_mcp_creates_and_merges_entries() {
        let dir = std::env::temp_dir().join(format!("wks-oc-mcp-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cwd = dir.to_str().unwrap();

        // Fresh file: both servers land under `mcp`.
        write_opencode_mcp(
            cwd,
            &[
                (
                    "workspacer",
                    json!({ "type": "remote", "url": "http://sup", "enabled": true }),
                ),
                (
                    "workspacer_ask",
                    json!({ "type": "remote", "url": "http://ask", "enabled": true, "timeout": 21_600_000u64 }),
                ),
            ],
        );
        let root: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("opencode.json")).unwrap())
                .unwrap();
        assert_eq!(root["mcp"]["workspacer"]["url"], "http://sup");
        assert_eq!(root["mcp"]["workspacer_ask"]["url"], "http://ask");
        assert_eq!(root["mcp"]["workspacer_ask"]["timeout"], 21_600_000u64);

        // Rewrite for a new session: existing config keys and unrelated MCP
        // servers survive; only the named entries move.
        std::fs::write(
            dir.join("opencode.json"),
            serde_json::to_string_pretty(&json!({
                "theme": "dark",
                "mcp": { "other": { "type": "remote", "url": "http://keep" } }
            }))
            .unwrap(),
        )
        .unwrap();
        write_opencode_mcp(
            cwd,
            &[(
                "workspacer_ask",
                json!({ "type": "remote", "url": "http://ask2", "enabled": true }),
            )],
        );
        let root: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("opencode.json")).unwrap())
                .unwrap();
        assert_eq!(root["theme"], "dark");
        assert_eq!(root["mcp"]["other"]["url"], "http://keep");
        assert_eq!(root["mcp"]["workspacer_ask"]["url"], "http://ask2");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ask_mcp_entry_is_remote_with_generous_timeout() {
        // API_BASE is a process-global OnceCell shared across the test binary,
        // so don't assert a specific host — another test may have set it first.
        let _ = crate::daemon::API_BASE.set("http://127.0.0.1:7777".to_string());
        let entry = ask_mcp_entry("sess-1").expect("API_BASE is set");
        assert_eq!(entry["type"], "remote");
        assert_eq!(entry["enabled"], true);
        let url = entry["url"].as_str().unwrap();
        assert!(url.ends_with("/mcp/ask/sess-1"), "url was {url}");
        // The whole point of the entry: outlive OpenCode's 5s remote-MCP
        // default while a question waits on a human.
        assert_eq!(entry["timeout"], 21_600_000u64);
    }

    #[test]
    fn model_ref_splits_provider_and_model() {
        // OpenCode's message `model` field is an object, not a string.
        assert_eq!(
            model_ref("anthropic/claude-sonnet-4"),
            Some(json!({ "providerID": "anthropic", "modelID": "claude-sonnet-4" }))
        );
        // Only the first slash splits the provider off; the rest is the model id.
        assert_eq!(
            model_ref("openrouter/meta-llama/llama-3.1"),
            Some(json!({ "providerID": "openrouter", "modelID": "meta-llama/llama-3.1" }))
        );
        // No provider prefix (or an empty half) → None, so the field is omitted
        // and OpenCode keeps its default rather than getting a malformed ref.
        assert!(model_ref("bare-model").is_none());
        assert!(model_ref("/x").is_none());
        assert!(model_ref("x/").is_none());
    }

    // ── plan: the `todowrite` tool IS the plan ─────────────────────────────

    /// A `message.part.updated` carrying one tool call, in the shape opencode
    /// actually sends (`properties.part` with `state.input`).
    fn tool_part(session: &str, call_id: &str, tool: &str, state: Value) -> Value {
        json!({
            "type": "message.part.updated",
            "properties": { "part": {
                "type": "tool",
                "sessionID": session,
                "callID": call_id,
                "tool": tool,
                "state": state,
            }}
        })
    }

    #[test]
    fn todowrite_is_a_plan_and_not_a_tool_card() {
        // `tool/todowrite` is the only todo tool opencode ships (v1.18.25) and
        // its input is `{ todos: [{ content, status }] }` — verified against the
        // shipped binary's own schema and its TUI renderer, which reads
        // `frame.input.todos[].content`.
        let ev = tool_part(
            "ses_parent",
            "call_1",
            "todowrite",
            json!({ "status": "completed", "input": { "todos": [
                { "content": "Read the adapter", "status": "completed" },
                { "content": "Wire the plan", "status": "in_progress" },
                { "content": "Test it", "status": "pending" },
            ]}}),
        );
        let updates = translate(&ev);
        let plan = updates
            .iter()
            .find_map(|u| match u {
                AgentUpdate::Plan(p) => Some(p),
                _ => None,
            })
            .expect("the todo list is the session's plan");
        assert_eq!(plan.steps.len(), 3);
        assert_eq!(plan.steps[0].content, "Read the adapter");
        assert_eq!(plan.steps[0].status, PlanStatus::Completed);
        assert_eq!(plan.steps[1].status, PlanStatus::InProgress);
        assert_eq!(plan.steps[2].status, PlanStatus::Pending);
        // The plan REPLACES the tool card: rendering both prints the same list
        // twice, once as a checklist and once as raw tool arguments.
        assert!(
            !updates
                .iter()
                .any(|u| matches!(u, AgentUpdate::ToolUse { .. })),
            "todowrite must not also render as a tool call"
        );
    }

    #[test]
    fn an_empty_todowrite_still_renders_as_a_tool_call() {
        // Degradation, not silence: if the input is missing or unreadable there
        // is no plan to show, and swallowing the call as well would lose the
        // fact that the agent did anything at all.
        let ev = tool_part(
            "ses_parent",
            "call_1",
            "todowrite",
            json!({ "status": "running", "input": {} }),
        );
        let updates = translate(&ev);
        assert!(!updates.iter().any(|u| matches!(u, AgentUpdate::Plan(_))));
        assert!(updates
            .iter()
            .any(|u| matches!(u, AgentUpdate::ToolUse { name, .. } if name == "todowrite")));
    }

    // ── subagents: the `task` tool and the child session it creates ────────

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
    fn a_task_call_opens_a_subagent_row_and_its_own_tool_card() {
        let running = tool_part(
            "ses_parent",
            "call_task_1",
            "task",
            json!({ "status": "running", "title": "explore the adapter", "input": {
                "subagent_type": "explore",
                "description": "Map the opencode adapter",
            }, "metadata": { "parentSessionId": "ses_parent", "sessionId": "ses_child" }}),
        );
        let updates = translate(&running);
        let subs = subagent_updates(&updates);
        assert_eq!(subs.len(), 1);
        // The id its own events go by, so it is listed once.
        assert_eq!(subs[0].id, "ses_child");
        assert_eq!(subs[0].status, SubagentStatus::Running);
        assert_eq!(subs[0].agent_type.as_deref(), Some("explore"));
        assert_eq!(
            subs[0].description.as_deref(),
            Some("Map the opencode adapter")
        );
        // The tool-call id is what nests the row under its own card in the GUI.
        assert_eq!(subs[0].tool_use_id.as_deref(), Some("call_task_1"));
        // Unlike todowrite, the dispatch is a real action of the PARENT's and
        // keeps its place in the timeline.
        assert!(updates
            .iter()
            .any(|u| matches!(u, AgentUpdate::ToolUse { name, .. } if name == "task")));
    }

    #[test]
    fn a_task_row_closes_on_every_terminal_state() {
        // opencode's tool states are pending/running/completed/error. A row
        // that never closes holds its parent busy forever, so anything that is
        // not one of the two live states must close it.
        for (state, expected) in [
            ("running", SubagentStatus::Running),
            ("completed", SubagentStatus::Complete),
            ("error", SubagentStatus::Complete),
        ] {
            let ev = tool_part(
                "ses_parent",
                "call_task_1",
                "task",
                json!({ "status": state, "input": { "subagent_type": "explore" },
                    "metadata": { "sessionId": "ses_child" } }),
            );
            let subs = translate(&ev);
            let subs = subagent_updates(&subs);
            assert_eq!(subs.len(), 1, "state {state} must still move the row");
            assert_eq!(subs[0].status, expected, "state {state}");
        }
        // Waiting, or refused before it ran: there is no subagent.
        for state in ["pending", "error"] {
            let call = json!({ "status": state, "input": { "subagent_type": "explore" } });
            let updates = translate(&tool_part("ses_parent", "call_task_1", "task", call));
            assert!(subagent_updates(&updates).is_empty(), "state {state}");
        }
    }

    // ── the server-wide stream: another session's traffic is not ours ──────

    #[test]
    fn event_session_id_reads_every_shape_opencode_sends() {
        assert_eq!(
            event_session_id(
                &json!({ "type": "session.idle", "properties": { "sessionID": "s1" }})
            ),
            Some("s1")
        );
        assert_eq!(
            event_session_id(&json!({ "type": "message.updated", "properties": {
                "info": { "sessionID": "s1", "id": "msg_1" }
            }})),
            Some("s1")
        );
        assert_eq!(
            event_session_id(&tool_part("s1", "c1", "bash", json!({}))),
            Some("s1")
        );
        // `session.updated` carries the session OBJECT; its own id is the id.
        assert_eq!(
            event_session_id(&json!({ "type": "session.updated", "properties": {
                "info": { "id": "s1", "parentID": "s0" }
            }})),
            Some("s1")
        );
        // A bare `properties.id` on a NON-session event is not a session id.
        // On `permission.updated` it is the permission's — reading it here would
        // make every approval look like another session's and drop it.
        assert_eq!(
            event_session_id(&json!({ "type": "permission.updated", "properties": {
                "id": "perm_1", "title": "bash"
            }})),
            None
        );
    }

    #[test]
    fn a_child_sessions_traffic_never_becomes_the_parents_conversation() {
        // `/event` is server-wide and a subagent is a session of its own, so the
        // child's answer and the child's tool calls both arrive on this stream.
        let child_text = json!({
            "type": "message.part.updated",
            "properties": { "part": {
                "type": "text", "sessionID": "ses_child", "text": "Here is my report.",
            }}
        });
        assert!(
            translate_scoped(&child_text, Some("ses_parent")).is_empty(),
            "a subagent's report must not render as the parent's answer"
        );
        // Unscoped, it WOULD have — which is what this guard exists to stop.
        assert!(translate(&child_text)
            .iter()
            .any(|u| matches!(u, AgentUpdate::AssistantText(_))));

        // The child's tool call lights up its row instead of the parent's log.
        let child_tool = tool_part("ses_child", "c9", "read", json!({ "status": "running" }));
        let updates = translate_scoped(&child_tool, Some("ses_parent"));
        assert!(!updates
            .iter()
            .any(|u| matches!(u, AgentUpdate::ToolUse { .. })));
        let subs = subagent_updates(&updates);
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].id, "ses_child");
        assert_eq!(subs[0].status, SubagentStatus::Running);
        assert_eq!(subs[0].last_tool_name.as_deref(), Some("read"));

        // The child going idle closes its row — and must NOT be read as the
        // parent going idle, which would end the parent's turn mid-flight.
        let child_idle =
            json!({ "type": "session.idle", "properties": { "sessionID": "ses_child" }});
        let updates = translate_scoped(&child_idle, Some("ses_parent"));
        assert!(!updates.iter().any(|u| matches!(u, AgentUpdate::Idle)));
        assert_eq!(
            subagent_updates(&updates)[0].status,
            SubagentStatus::Complete
        );

        // A child that FAILS also closes, and its message stays on its own row.
        // Raised as the parent's error it would mark a healthy session failed
        // with a message it never hit.
        let child_err = json!({ "type": "session.error", "properties": {
            "sessionID": "ses_child", "error": { "message": "child blew up" }
        }});
        let updates = translate_scoped(&child_err, Some("ses_parent"));
        assert!(!updates.iter().any(|u| matches!(u, AgentUpdate::Error(_))));
        let row = subagent_updates(&updates)[0];
        assert_eq!(row.status, SubagentStatus::Complete);
        assert_eq!(row.last_tool_summary.as_deref(), Some("child blew up"));
        // The PARENT's own error is untouched by any of this.
        let mine = json!({ "type": "session.error", "properties": {
            "sessionID": "ses_parent", "error": { "message": "mine" }
        }});
        assert_eq!(
            translate_scoped(&mine, Some("ses_parent")),
            vec![AgentUpdate::Error("mine".to_string())]
        );
    }

    #[test]
    fn our_own_and_unstamped_events_pass_through_untouched() {
        // The parent's own events are unaffected by the filter.
        let mine = json!({ "type": "session.idle", "properties": { "sessionID": "ses_parent" }});
        assert_eq!(
            translate_scoped(&mine, Some("ses_parent")),
            vec![AgentUpdate::Idle]
        );
        // And an event that names no session at all is KEPT: the filter is a
        // safety net over a stream that evolves quickly, and a shape we have
        // not seen must not go silently missing.
        let unstamped = json!({ "type": "session.error", "properties": {
            "error": { "message": "boom" }
        }});
        assert_eq!(
            translate_scoped(&unstamped, Some("ses_parent")),
            translate(&unstamped)
        );
        assert!(!translate_scoped(&unstamped, Some("ses_parent")).is_empty());
    }
}
