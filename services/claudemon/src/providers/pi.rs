//! Pi adapter — translate `pi --mode rpc` events into claudemon's session model.
//!
//! Pi (the `@earendil-works/pi-coding-agent` harness) exposes an RPC mode that
//! speaks strict LF-delimited JSONL over stdio: each line is a JSON object
//! tagged with a `type`. We send `{"type":"prompt","message":...}` for each
//! user turn and consume the streamed events: `agent_start`/`agent_end` and
//! `turn_start`/`turn_end` (lifecycle), `message_update` carrying an
//! `assistantMessageEvent` (streamed text deltas), `message_end`/`turn_end`
//! (whose message object carries token usage), and `tool_execution_start`
//! (tool calls).
//!
//! Pi's core auto-runs tools without an approval gate; approvals only appear
//! when a permission *extension* is loaded (ours, or the user's), which prompts
//! via the bidirectional
//! Extension UI protocol (`extension_ui_request` with a `confirm`/`select`
//! dialog). We answer those: YOLO accepts inline; otherwise we surface the
//! request and forward the user's /approve decision as an `extension_ui_response`.
//!
//! What other providers get through flags and MCP config comes to Pi in one
//! generated `-e` extension (see [`EXTENSION_TEMPLATE`]): Workspacer's tools,
//! AskUserQuestion, and the approvals of a session that is to ask.
//!
//! The pure `translate(event)` is unit-tested; the live stdio client needs a
//! real `pi` binary to validate end-to-end.

use crate::agent_shim::{AgentProcess, EngineRecord, Record, Stream};
use crate::background_process::BackgroundCommand;
use crate::child_env::SanitizeChildEnvironment;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::Context;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
#[cfg(test)]
use tokio::process::ChildStdin;
use tokio::process::Command;
use tokio::sync::{broadcast, mpsc};

use super::updates::{now_rfc3339, rfc3339_of_ms};
use super::{
    apply_updates, find, note_user_send, set_mode, started, AgentUpdate, Facade, ModelInfo,
    UsageAcc,
};
use crate::session::conversation::{ConversationItem, Step};
use crate::session::prompt_cache::row_timestamp_ms;
use crate::session::state::{PendingOwner, PendingWrite, SessionMode, Used};
use crate::session::{ConversationStore, ModelSwitch, SessionStore};

mod typed;
use typed::{Sent, Typed};

/// List the models Pi can launch with (cached; see [`super::cached_or_fetch`]).
pub async fn list_models(bin: &str, cwd: &str) -> anyhow::Result<Vec<ModelInfo>> {
    let (owned_bin, owned_cwd) = (bin.to_owned(), cwd.to_owned());
    super::cached_or_refresh(format!("pi:{bin}"), async move {
        fetch_models(&owned_bin, &owned_cwd).await
    })
    .await
}

/// Live query via Pi's RPC `get_available_models`: boot a throwaway
/// `pi --mode rpc`, ask for the catalog, then drop the process. Pi only returns
/// models for providers the user has authed, so an empty list (no login) is
/// normal — the picker then falls back to free text. Each model carries
/// `provider` + `id`; we join them as `provider/id`, the form `--model` accepts.
async fn fetch_models(bin: &str, cwd: &str) -> anyhow::Result<Vec<ModelInfo>> {
    let mut child = Command::new(bin)
        .arg("--mode")
        .arg("rpc")
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .scrub_host_authority()
        .no_console_window()
        .spawn()
        .with_context(|| format!("spawning `{bin} --mode rpc`"))?;

    let mut stdin = child.stdin.take().context("pi rpc: no stdin")?;
    let stdout = child.stdout.take().context("pi rpc: no stdout")?;
    let mut lines = BufReader::new(stdout).lines();

    write_msg(
        &mut stdin,
        &json!({ "type": "get_available_models", "id": "models" }),
    )
    .await?;

    let read = async {
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("command").and_then(Value::as_str) != Some("get_available_models") {
                continue;
            }
            let arr = value
                .get("data")
                .and_then(|d| d.get("models"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let models = arr
                .iter()
                .filter_map(|m| {
                    let provider = m.get("provider").and_then(Value::as_str)?;
                    let id = m.get("id").and_then(Value::as_str)?;
                    let full = format!("{provider}/{id}");
                    Some(ModelInfo {
                        id: full.clone(),
                        label: full,
                        default: false,
                        effort_levels: vec![],
                        // Pi reports no reasoning-effort metadata.
                        default_effort: None,
                        default_context_window: None,
                        max_context_window: None,
                        effective_context_window_percent: None,
                    })
                })
                .collect::<Vec<_>>();
            return Ok(models);
        }
        anyhow::bail!("pi rpc closed before answering get_available_models");
    };

    let result = tokio::time::timeout(std::time::Duration::from_secs(10), read)
        .await
        .context("timed out listing pi models")?;
    let _ = child.start_kill();
    result
}

/// Translate one Pi RPC event into zero or more typed updates. Pure and total:
/// unknown event types and missing fields yield an empty/partial result rather
/// than an error. `extension_ui_request` is handled out of band (it needs a
/// reply), so it is intentionally *not* translated here.
pub fn translate(event: &Value) -> Vec<AgentUpdate> {
    let ty = event.get("type").and_then(Value::as_str).unwrap_or("");
    let mut out = Vec::new();

    match ty {
        // The agent loop started / a single LLM turn started → working.
        "agent_start" | "turn_start" => out.push(AgentUpdate::Busy),

        // The whole agent loop finished → ready for the next prompt. (A
        // `turn_end` is only *one* round within the loop; more turns may follow,
        // so it must NOT flip us back to Input — we only pull its usage below.)
        // Nor does it while Pi waits to try a failed request again, which
        // somebody may stop.
        "agent_end" if event["willRetry"] == true => {}
        "agent_end" => out.push(AgentUpdate::Idle),
        "auto_retry_end" if event["success"] == false => out.push(AgentUpdate::Idle),

        "turn_end" => {
            if let Some(u) = event.get("message").and_then(usage_from) {
                out.push(u);
            }
        }

        // Streamed assistant output. Only text deltas land in the conversation;
        // thinking / tool-call deltas are skipped (tool calls arrive as their
        // own `tool_execution_start`).
        "message_update" => {
            out.push(AgentUpdate::Busy);
            if let Some(ev) = event.get("assistantMessageEvent") {
                if ev.get("type").and_then(Value::as_str) == Some("text_delta") {
                    if let Some(delta) = ev.get("delta").and_then(Value::as_str) {
                        if !delta.is_empty() {
                            out.push(AgentUpdate::AssistantText(delta.to_string()));
                        }
                    }
                }
            }
        }

        // End of one assistant message — carries final token usage. Text was
        // already streamed via `message_update`, so we don't re-emit it.
        "message_end" => {
            if let Some(u) = event.get("message").and_then(usage_from) {
                out.push(u);
            }
        }

        "tool_execution_start" => {
            let id = event
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = event
                .get("toolName")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let input = event.get("args").cloned().unwrap_or(Value::Null);
            out.push(AgentUpdate::ToolUse { id, name, input });
        }

        "tool_execution_end" => out.push(AgentUpdate::ToolResult {
            tool_use_id: event
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            content: content_text(event.pointer("/result/content")),
            is_error: event.get("isError").and_then(Value::as_bool) == Some(true),
        }),

        "extension_error" => {
            if let Some(msg) = event.get("error").and_then(Value::as_str) {
                // The agent goes on without the extension.
                out.push(AgentUpdate::SideError(msg.to_string()));
            }
        }

        _ => {}
    }

    out
}

/// What went wrong with a turn that Pi ends with `message`, by its
/// `stopReason`; `None` also for one the user stopped. Pi may still go on: it
/// tries again, or compacts first.
fn fell_short(message: &Value) -> Option<AgentUpdate> {
    let reason = message["stopReason"].as_str()?;
    if reason == "error" {
        let why = message["errorMessage"].as_str();
        return Some(AgentUpdate::Error(why.unwrap_or("its turn failed").into()));
    }
    super::cut_short("Pi", reason)
}

/// The turn ends as failed: Pi does not go on.
fn gave_up(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    why: AgentUpdate,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
) {
    for updates in [vec![AgentUpdate::Busy], vec![why, AgentUpdate::Idle]] {
        apply_updates(store, conv, session_id, updates, cur_mode, acc);
    }
}

/// The turn of a headless Pi.
#[derive(Default)]
struct Turn {
    /// The agent works on it, or waits to try again.
    is_on: bool,
    /// What was wrong with its last message, if Pi gives up on it.
    fell: Option<AgentUpdate>,
    /// It fell short and the agent rests: when that is the end of it, for a Pi
    /// that does not say so.
    over_at: Option<tokio::time::Instant>,
    /// Pi says itself when it rests for good.
    settles: bool,
    /// Pi took a message in.
    has_begun: bool,
    /// It failed while a dialog was on screen, whose answer ends it.
    ends_with_dialog: bool,
}

impl Turn {
    /// Take in `event`. Pi before 0.80.4 has no `agent_settled`: that it goes
    /// on shows in what comes next.
    fn take(&mut self, event: &Value) {
        // Since 0.80.4, and a prompt's `disposition` since 0.99.
        self.settles |=
            event["type"] == "agent_settled" || event["data"]["disposition"].is_string();
        self.has_begun |= event["type"] == "message_start" && event["message"]["role"] == "user";
        let rests = match event["type"].as_str() {
            Some("agent_start") => {
                self.is_on = true;
                self.ends_with_dialog = false;
                false
            }
            Some("compaction_start") => false,
            Some("message_end") if event["message"]["role"] == "assistant" => {
                self.fell = fell_short(&event["message"]);
                false
            }
            Some("agent_end" | "compaction_end") => event["willRetry"] != true,
            Some("auto_retry_end") if event["success"] == false => {
                // The user stopped it.
                if event["finalError"] == "Retry cancelled" {
                    self.fell = None;
                }
                true
            }
            Some("agent_settled") => true,
            _ => return,
        };
        // One may compact in the middle of its work.
        if rests && self.fell.is_none() && event["type"] != "compaction_end" {
            self.is_on = false;
        }
        let settles = || tokio::time::Instant::now() + SETTLES_WITHIN;
        self.over_at = (rests && self.fell.is_some()).then(settles);
    }

    /// Whether `event` refuses the message that carried the role instructions.
    fn lost_its_role(&self, event: &Value) -> bool {
        !self.has_begun && refused(event).is_some()
    }

    /// When to give up on it, unless Pi will say so.
    fn waits_until(&self) -> Option<tokio::time::Instant> {
        self.over_at.filter(|_| !self.settles)
    }

    /// Why the turn failed, if it rests after that: Pi does not go on.
    fn given_up(&mut self) -> Option<AgentUpdate> {
        self.over_at.take()?;
        self.is_on = false;
        self.fell.take()
    }

    /// Whether the chat ends in what was wrong: a journal that is read again
    /// has no record of an end that Pi did not tell.
    fn is_told(&self, conv: &ConversationStore, session_id: &str) -> bool {
        match &self.fell {
            Some(AgentUpdate::Error(why)) => conv.ends_in_error(session_id, why),
            Some(AgentUpdate::CutShort(why)) => conv.ends_in_notice(session_id, why),
            _ => false,
        }
    }

    /// Give up on the turn if it fell short and Pi, which will not say so,
    /// rests.
    fn give_up(
        &mut self,
        store: &SessionStore,
        conv: &ConversationStore,
        session_id: &str,
        cur_mode: &mut SessionMode,
        acc: &mut UsageAcc,
        dialogs: &std::collections::VecDeque<Value>,
    ) {
        if self.waits_until().is_none() {
            return;
        }
        let is_told = self.is_told(conv, session_id);
        if let Some(why) = self.given_up() {
            self.fails(
                store, conv, session_id, why, is_told, cur_mode, acc, dialogs,
            );
        }
    }

    /// The turn ends as failed, which the chat may have. A dialog on screen
    /// stays there: Pi still waits for its answer.
    #[allow(clippy::too_many_arguments)]
    fn fails(
        &mut self,
        store: &SessionStore,
        conv: &ConversationStore,
        session_id: &str,
        why: AgentUpdate,
        is_told: bool,
        cur_mode: &mut SessionMode,
        acc: &mut UsageAcc,
        dialogs: &std::collections::VecDeque<Value>,
    ) {
        self.ends_with_dialog = *cur_mode == SessionMode::Approval && !dialogs.is_empty();
        let mut updates = match why {
            AgentUpdate::Error(why) | AgentUpdate::CutShort(why) if is_told => {
                store.note_turn_fault(session_id, Some(&why));
                vec![]
            }
            why if self.ends_with_dialog => vec![why],
            why => return gave_up(store, conv, session_id, why, cur_mode, acc),
        };
        if !self.ends_with_dialog {
            updates.push(AgentUpdate::Idle);
        }
        apply_updates(store, conv, session_id, updates, cur_mode, acc);
    }

    /// A dialog was answered: that may have been all that was left of a turn
    /// that failed.
    fn is_answered(
        &mut self,
        store: &SessionStore,
        conv: &ConversationStore,
        session_id: &str,
        cur_mode: &mut SessionMode,
        acc: &mut UsageAcc,
        dialogs: &std::collections::VecDeque<Value>,
    ) {
        if dialogs.is_empty() && std::mem::take(&mut self.ends_with_dialog) {
            let end = vec![AgentUpdate::Idle];
            apply_updates(store, conv, session_id, end, cur_mode, acc);
        }
    }
}

/// Until `at`, or forever.
async fn until(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// How long after the agent's end a headless Pi has said that it compacts, if
/// it does. It may have to renew its sign-in first.
const SETTLES_WITHIN: std::time::Duration = std::time::Duration::from_secs(5);

/// How long the file of a Pi terminal is quiet before a turn that fell short
/// counts as given up, for a Pi that does not tell its terminal what it does
/// ([`follow_status`]): nothing in the file says so, and the longest wait
/// before Pi tries again is 8 s.
const GIVES_UP_AFTER: std::time::Duration = std::time::Duration::from_secs(30);

/// The same for one that does, and is at rest. Its file is read only now and
/// then, so the two may be told out of order.
const RESTS_AFTER: std::time::Duration = std::time::Duration::from_secs(1);

/// Extract a `Usage` update from a Pi message object (`usage` + `model`). Pi's
/// unified API has used a few key spellings across versions, so we probe the
/// common ones defensively.
fn usage_from(message: &Value) -> Option<AgentUpdate> {
    let usage = message.get("usage");
    let pick = |keys: &[&str]| -> Option<u64> {
        let u = usage?;
        keys.iter().find_map(|k| u.get(*k).and_then(Value::as_u64))
    };
    let input = pick(&[
        "input",
        "inputTokens",
        "input_tokens",
        "promptTokens",
        "prompt_tokens",
    ]);
    let output = pick(&[
        "output",
        "outputTokens",
        "output_tokens",
        "completionTokens",
        "completion_tokens",
    ]);
    let cost = usage
        .and_then(|u| u.get("cost"))
        .and_then(|c| {
            c.as_f64()
                .or_else(|| c.get("total").and_then(Value::as_f64))
        })
        .or_else(|| message.get("cost").and_then(Value::as_f64));
    let model = message
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if input.is_none() && output.is_none() && cost.is_none() && model.is_none() {
        return None;
    }
    // Context occupancy — Pi's own formula (compaction.ts): totalTokens when
    // present, else input + output + both cache tiers.
    let total = pick(&["totalTokens", "total_tokens", "total"]);
    let cache_read = pick(&["cacheRead", "cache_read", "cacheReadTokens"]);
    let cache_write = pick(&["cacheWrite", "cache_write", "cacheWriteTokens"]);
    let context_tokens = total.filter(|t| *t > 0).or_else(|| {
        if input.is_some() || output.is_some() {
            Some(
                input.unwrap_or(0)
                    + output.unwrap_or(0)
                    + cache_read.unwrap_or(0)
                    + cache_write.unwrap_or(0),
            )
        } else {
            None
        }
    });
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

/// Build Pi's RPC `set_model` command from a picker id (`provider/modelId`, the
/// form `fetch_models` emits). Pi wants the provider and model as separate
/// fields; only the first `/` splits them (a model id may contain more). Returns
/// None for an id without a provider prefix, so the caller skips a malformed
/// switch rather than sending one Pi will reject.
fn set_model_msg(id: &str) -> Option<Value> {
    let (provider, model_id) = id.split_once('/')?;
    if provider.is_empty() || model_id.is_empty() {
        return None;
    }
    Some(json!({ "type": "set_model", "provider": provider, "modelId": model_id }))
}

/// A short human summary for an Extension UI dialog request, for the approval card.
fn dialog_summary(req: &Value) -> Option<String> {
    req.get("message")
        .and_then(Value::as_str)
        .or_else(|| req.get("title").and_then(Value::as_str))
        .or_else(|| req.get("placeholder").and_then(Value::as_str))
        .map(str::to_owned)
}

// ── Provider port ───────────────────────────────────────────────────────────

/// Pi's [`ProviderAdapter`](super::adapter::ProviderAdapter): a managed
/// driver with a live model catalog and nothing else the engine branches on.
pub struct PiAdapter;

/// The one Pi adapter, returned by [`super::adapter::managed_adapter`].
pub static ADAPTER: PiAdapter = PiAdapter;

impl super::adapter::ProviderAdapter for PiAdapter {
    fn provider(&self) -> crate::session::state::Provider {
        crate::session::state::Provider::Pi
    }

    /// Pi has no system-prompt channel wired: its RPC mode (the only shape
    /// that takes instructions) prepends them to the first `prompt`.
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
            launch.used,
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

/// Spawn and drive a Pi-managed session in the background. Returns immediately;
/// the session id is already registered in `store` by the caller.
///
/// Two shapes, mirroring the Codex hybrid split:
///   - **Hybrid (default):** the native Pi TUI runs in a PTY (the Term view),
///     pinned to our canonical session id via `--session-id`, and the GUI is
///     driven by tailing the session JSONL Pi writes for that id. GUI prompts
///     are pasted into the TUI; approvals happen in the Term.
///   - **RPC (supervisors):** `pi --mode rpc` headless — needed because the
///     facade's role instructions must be prepended programmatically and the
///     dialogs must surface as GUI approvals; a supervisor has no human at a
///     Term.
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
    used: Used,
) {
    // Claimed before the task starts: on a restart this driver's tail can
    // outlive its own lifetime, and must not tear down a successor.
    let generation = store.claim_generation(&session_id);
    tokio::spawn(async move {
        let launched_at = crate::session::prompt_cache::now_ms();
        let headless = facade.mcp_url.is_some() || facade.instructions.is_some();
        // Both shapes get a generated `-e` extension (see EXTENSION_TEMPLATE).
        let extension = write_extension(&session_id, &facade, yolo);
        let ask_ext = extension.as_ref().ok().cloned();
        // Questions stay prose without it. Workspacer's tools and the
        // approvals of a session that is to ask do not exist without it.
        let missing = extension.err().filter(|_| headless || !yolo);
        let result = if let Some(error) = missing {
            let (tx, rx) = mpsc::unbounded_channel();
            store.register_managed_input(&session_id, tx);
            super::failed_to_start(&store, &conv, &session_id, "Pi", &error, rx).await;
            Err(error)
        } else if headless {
            let cfg = RpcConfig {
                session_id: session_id.clone(),
                cwd: cwd.clone(),
                model,
                bin: bin.clone(),
                yolo,
                facade: facade.clone(),
                used,
                ask_ext: ask_ext.clone(),
                launched_at: Some(launched_at),
                sent: Vec::new(),
                stint: String::new(),
            };
            run_session(&store, &conv, &cfg).await
        } else {
            run_tui_session(
                &store,
                &conv,
                &session_id,
                &cwd,
                model,
                &bin,
                ask_ext.as_deref(),
                None,
                Some(launched_at),
            )
            .await
        };
        if let Err(err) = result {
            tracing::warn!(?err, session = %session_id, "pi managed session ended with error");
        }
        if let Some(path) = &ask_ext {
            let _ = std::fs::remove_file(path); // best-effort; a leak is inert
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

/// The generated extension of one session. What varies is spliced in as JSON,
/// so any URL stays a valid TS string.
///
/// It registers Workspacer's MCP server with Pi's own MCP client, which a Pi
/// older than 0.99 does not have. AskUserQuestion is a tool of its own and
/// works there too: the ask endpoint is streamable HTTP in its simplest legal
/// form (one JSON-RPC POST in, one JSON response out, no SSE), so one
/// `node:http` request per question suffices.
/// `node:http` rather than `fetch` on purpose — the endpoint sends *nothing*
/// (not even headers) until the user answers, legitimately hours later, and
/// node's fetch (undici) gives up on headerless responses after ~5 minutes.
const EXTENSION_TEMPLATE: &str = r##"// Generated by workspacer (claudemon) for one pi session - do not edit.
// Registers an AskUserQuestion tool that forwards to the daemon, which parks
// a structured question card in the GUI and responds once the user answers.
import { request } from "node:http";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";

const ASK_URL: string | null = __ASK_URL__;
// Workspacer's own tools, for a session that has them.
const MCP_URL: string | null = __MCP_URL__;
// Whether the user is asked before a tool runs.
const ASKS = __ASKS__;
// Nothing but reading. Calls a `codemode` script makes are asked about one by one.
const UNASKED = new Set([
  "read", "grep", "find", "ls", "AskUserQuestion", "tool_search", "codemode",
  "list_mcp_resources", "list_mcp_resource_templates",
]);

function callAsk(args: unknown, signal?: AbortSignal): Promise<string> {
  return new Promise((resolve, reject) => {
    const req = request(
      ASK_URL!,
      { method: "POST", headers: { "content-type": "application/json" } },
      (res) => {
        const chunks: Buffer[] = [];
        res.on("data", (c: Buffer) => chunks.push(c));
        res.on("error", reject);
        res.on("end", () => {
          try {
            const rpc = JSON.parse(Buffer.concat(chunks).toString("utf8"));
            if (rpc.error) throw new Error(rpc.error.message || "AskUserQuestion failed");
            const content = Array.isArray(rpc.result?.content) ? rpc.result.content : [];
            const text = content
              .filter((c: { type?: string }) => c && c.type === "text")
              .map((c: { text?: string }) => c.text || "")
              .join("\n");
            // Tool-level failure (answer timeout, session closed) - throw so
            // pi reports isError to the LLM instead of a fake answer.
            if (rpc.result?.isError) throw new Error(text || "AskUserQuestion failed");
            resolve(text || "(no answer)");
          } catch (err) {
            reject(err);
          }
        });
      },
    );
    req.on("error", reject);
    signal?.addEventListener("abort", () => req.destroy(new Error("aborted")));
    req.end(
      JSON.stringify({
        jsonrpc: "2.0",
        id: 1,
        method: "tools/call",
        params: { name: "AskUserQuestion", arguments: args },
      }),
    );
  });
}

// The command or file first: a card shows only the start.
function describe(input: unknown): string {
  const fields = (input ?? {}) as Record<string, unknown>;
  const text = typeof fields.command === "string" ? fields.command
    : typeof fields.path === "string" ? fields.path + "\n" + JSON.stringify(input)
    : JSON.stringify(input ?? {});
  return text.length > 4000 ? text.slice(0, 4000) + " …" : text;
}

export default function (pi: ExtensionAPI) {
  if (ASKS) {
    pi.on("tool_call", async (event, ctx) => {
      if (UNASKED.has(event.toolName)) return;
      if (MCP_URL && event.toolName.startsWith("mcp__workspacer__")) return;
      const allowed = await ctx.ui.confirm(`Allow ${event.toolName}?`, describe(event.input), { signal: ctx.signal });
      if (!allowed) return { block: true, reason: "The user denied this." };
    });
  }

  if (MCP_URL) {
    if (typeof pi.registerMcpServer === "function") {
      pi.registerMcpServer("workspacer", { url: MCP_URL, exposure: "direct", timeout: __TOOL_SECONDS__ });
    } else {
      // Thrown while loading, it would take the questions and approvals along.
      pi.on("session_start", () => {
        throw new Error("This version of Pi cannot use Workspacer's tools. Update Pi (npm install -g @earendil-works/pi-coding-agent).");
      });
    }
  }

  if (!ASK_URL) return;
  // Name, schema, and description mirror Claude Code's native AskUserQuestion
  // (and the daemon endpoint's MCP tool), so questions parse straight into the
  // GUI's picker and prompts written for Claude keep working under pi.
  pi.registerTool({
    name: "AskUserQuestion",
    label: "Ask User Question",
    description:
      "Ask the user one or more multiple-choice questions through the workspacer GUI and wait for their answer. The call blocks until the user responds, so use it whenever a decision is genuinely the user's to make (ambiguous requirements, destructive actions, a fork in the road you should not pick alone) rather than guessing. Each question offers a short list of options; the result reports the option the user chose (or their free-form text) per question.",
    parameters: Type.Object({
      questions: Type.Array(
        Type.Object({
          question: Type.String({ description: "The question to ask the user" }),
          header: Type.Optional(Type.String({ description: "Short label for the question" })),
          multiSelect: Type.Optional(Type.Boolean({ description: "Allow selecting multiple options" })),
          options: Type.Array(
            Type.Object({
              label: Type.String({ description: "The choice shown to the user" }),
              description: Type.Optional(Type.String({ description: "What picking this option means" })),
            }),
          ),
        }),
      ),
    }),
    async execute(_toolCallId: string, params: unknown, signal?: AbortSignal) {
      const text = await callAsk(params, signal);
      return { content: [{ type: "text", text }] };
    },
  });
}
"##;

/// Render the extension for one session. Values are embedded through a JSON
/// string encoder so a hostile/odd URL can't escape the TS string literal.
fn extension_source(ask_url: Option<&str>, mcp_url: Option<&str>, asks: bool) -> String {
    EXTENSION_TEMPLATE
        .replace("__ASKS__", &json!(asks).to_string())
        .replace(
            "__TOOL_SECONDS__",
            &workspacer_kernel::AGENT_TOOL_SECONDS.to_string(),
        )
        .replace("__ASK_URL__", &json!(ask_url).to_string())
        .replace("__MCP_URL__", &json!(mcp_url).to_string())
}

/// Write the per-session extension for `-e <file>`. `-e` loads pre-trust and
/// works in both RPC and TUI modes, and (unlike a config file) keeps the
/// per-session URLs out of shared/project pi config where they would go stale
/// or leak between sessions. Lives in the OS temp dir keyed by session id, for
/// its owner alone: the facade's URL holds a credential. The spawn wrapper
/// removes it when the session ends.
fn write_extension(
    session_id: &str,
    facade: &Facade,
    yolo: bool,
) -> anyhow::Result<std::path::PathBuf> {
    use std::io::Write;
    let api_base = crate::daemon::API_BASE.get();
    let ask_url = api_base.map(|base| format!("{base}/mcp/ask/{session_id}"));
    // A name of its own: the driver before this one may still be taking its
    // file away.
    let name = format!("workspacer-pi-{session_id}-{}.ts", uuid::Uuid::new_v4());
    let path = std::env::temp_dir().join(name);
    let source = extension_source(ask_url.as_deref(), facade.mcp_url.as_deref(), !yolo);
    let mut options = std::fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(&path)
        .and_then(|mut file| file.write_all(source.as_bytes()))
        .with_context(|| format!("writing Pi's extension to {}", path.display()))?;
    Ok(path)
}

// ── Hybrid (TUI + session-file tail) ────────────────────────────────────────

/// Where Pi may keep the sessions of a project: `agent/sessions/--<cwd>--/` in
/// `~/.pi`, where the encoding strips a leading separator and turns `/ \ :`
/// into `-` (mirrors `session-manager.ts`'s `safePath`), or where the user has
/// it keep them.
fn pi_session_dirs(cwd: &str) -> Vec<std::path::PathBuf> {
    let Some(dirs) = directories::BaseDirs::new() else {
        return Vec::new();
    };
    let home = dirs.home_dir();
    let path = |text: &str| match text.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => std::path::Path::new(cwd).join(text),
    };
    let set = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let agent = set("PI_CODING_AGENT_DIR").map_or_else(|| home.join(".pi/agent"), |dir| path(&dir));
    let settings = std::fs::read(agent.join("settings.json")).unwrap_or_default();
    let settings: Value = serde_json::from_slice(&settings).unwrap_or_default();
    let trimmed = cwd.trim_start_matches(['/', '\\']);
    let encoded = format!("--{}--", trimmed.replace(['/', '\\', ':'], "-"));
    [
        set("PI_CODING_AGENT_SESSION_DIR"),
        settings["sessionDir"].as_str().map(str::to_owned),
    ]
    .iter()
    .flatten()
    .map(|dir| path(dir))
    .chain([agent.join("sessions").join(encoded)])
    .collect()
}

/// Find the session JSONL Pi writes for our pinned id: `<ts>_<session_id>.jsonl`
/// in the project's session dir. Polls until it appears or the session ends: Pi
/// creates it when the user first says something, whenever that is.
async fn discover_session_file(
    store: &SessionStore,
    session_id: &str,
    cwd: &str,
) -> Option<std::path::PathBuf> {
    loop {
        store.get(session_id)?;
        if let Some(path) = session_file(session_id, cwd) {
            return Some(path);
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

/// The file in which Pi keeps the conversation of `session_id`, once anything
/// was said in it.
fn session_file(session_id: &str, cwd: &str) -> Option<std::path::PathBuf> {
    let suffix = format!("_{session_id}.jsonl");
    pi_session_dirs(cwd)
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.ends_with(&suffix))
        })
        .map(|entry| entry.path())
}

/// Whether Pi has the conversation of a session in `cwd` to go on with.
pub(crate) fn remembers(session_id: &str, cwd: &str) -> bool {
    session_file(session_id, cwd).is_some()
}

/// Collect the plain text out of a Pi message `content` (a string, or an array
/// of blocks where text blocks carry `text`).
fn content_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

/// Translate one Pi session-file entry into typed updates. Pure and total.
///
/// Session entries are whole units appended after the fact (`{type:"message",
/// message:{…}}` and friends) — unlike the RPC stream there are no start/end
/// lifecycle events, so busy/idle is inferred: a user message means a turn is
/// beginning (Busy); an assistant message that stopped for tool use means more
/// is coming (Busy); any other assistant stop means the turn is over (Idle).
pub fn translate_session_entry(entry: &Value) -> Vec<AgentUpdate> {
    let mut out = Vec::new();
    match entry.get("type").and_then(Value::as_str).unwrap_or("") {
        "message" => {
            let Some(message) = entry.get("message") else {
                return out;
            };
            match message.get("role").and_then(Value::as_str).unwrap_or("") {
                "user" => {
                    let text = content_text(message.get("content"));
                    if !text.trim().is_empty() {
                        out.push(AgentUpdate::UserText(text));
                    }
                    out.push(AgentUpdate::Busy);
                }
                "assistant" => {
                    for block in message
                        .get("content")
                        .and_then(Value::as_array)
                        .map(|a| a.as_slice())
                        .unwrap_or(&[])
                    {
                        match block.get("type").and_then(Value::as_str).unwrap_or("") {
                            "text" => {
                                if let Some(text) = block.get("text").and_then(Value::as_str) {
                                    if !text.trim().is_empty() {
                                        out.push(AgentUpdate::AssistantText(text.to_string()));
                                    }
                                }
                            }
                            "toolCall" | "tool_call" => {
                                let id = block
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                let name = block
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("tool")
                                    .to_string();
                                let input = block
                                    .get("arguments")
                                    .or_else(|| block.get("args"))
                                    .cloned()
                                    .unwrap_or(Value::Null);
                                out.push(AgentUpdate::ToolUse { id, name, input });
                            }
                            _ => {} // thinking etc.
                        }
                    }
                    if let Some(u) = usage_from(message) {
                        out.push(u);
                    }
                    let stop = message
                        .get("stopReason")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if stop.to_ascii_lowercase().contains("tool") {
                        out.push(AgentUpdate::Busy); // tool round — more coming
                    } else {
                        out.push(AgentUpdate::Idle);
                    }
                }
                "toolResult" => {
                    let tool_use_id = message
                        .get("toolCallId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let content = {
                        let t = content_text(message.get("content"));
                        if t.is_empty() {
                            message
                                .get("output")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string()
                        } else {
                            t
                        }
                    };
                    let is_error = message
                        .get("isError")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    out.push(AgentUpdate::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    });
                }
                _ => {} // custom / bashExecution / branch summaries — not conversation
            }
        }
        "model_change" => {
            let provider = entry.get("provider").and_then(Value::as_str);
            let model_id = entry.get("modelId").and_then(Value::as_str);
            if let Some(m) = model_id {
                let full = match provider {
                    Some(p) => format!("{p}/{m}"),
                    None => m.to_string(),
                };
                out.push(AgentUpdate::Usage {
                    model: Some(full),
                    input_tokens: None,
                    output_tokens: None,
                    cached_input_tokens: None,
                    cost_usd: None,
                    context_tokens: None,
                    context_window: None,
                });
            }
        }
        _ => {} // session header, labels, compaction, thinking_level_change, …
    }
    out
}

/// When Pi began the conversation in the file at `path`, in milliseconds.
fn began_at(path: &std::path::Path) -> Option<i64> {
    use std::io::BufRead;
    let mut header = String::new();
    let mut file = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    file.read_line(&mut header).ok()?;
    row_timestamp_ms(&serde_json::from_str(&header).ok()?)
}

/// What the chat says when Pi no longer has the conversation it is of.
fn lost_memory() -> ConversationItem {
    ConversationItem::AssistantNotice {
        text: "This is a new Pi conversation. The agent does not remember what was said before."
            .into(),
        notice: true,
        timestamp: now_rfc3339(),
    }
}

/// Whether the chat began before `launch`, in milliseconds.
fn is_older(conv: &ConversationStore, session_id: &str, launch: i64) -> bool {
    let (_, items) = conv.snapshot(session_id).unwrap_or_default();
    items.iter().any(|item| {
        let at = row_timestamp_ms(&json!(item));
        at.is_some_and(|at| at < launch)
    })
}

/// Tail the Pi session JSONL by byte offset, folding each complete line through
/// [`translate_session_entry`] + the shared apply path. Replays already-written
/// history first (a resumed session repopulates the GUI), then polls for
/// appends. Ends when the session is deregistered or the file vanishes, or
/// having read the rest once its TUI is gone (`over`). Returns the mode it
/// ended in.
///
/// The file is the chat's source, line by line. `launched_at`: when the TUI
/// was started, in milliseconds. `is_new`: by this engine, so a file that began
/// since holds nothing of the past. `at_work`: see [`follow_status`].
#[allow(clippy::too_many_arguments)]
async fn tail_session_file(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    path: &std::path::Path,
    launched_at: Option<i64>,
    is_new: bool,
    at_work: &tokio::sync::watch::Receiver<Option<bool>>,
    // Messages that are in the chat before Pi writes them down.
    sent: &Mutex<Sent>,
    // Told once the chat has what the file already held.
    is_read: Option<&tokio::sync::watch::Sender<bool>>,
    mut over: tokio::sync::watch::Receiver<bool>,
) -> anyhow::Result<SessionMode> {
    use tokio::io::{AsyncBufReadExt, AsyncSeekExt};
    let life = path.to_string_lossy();
    let read_before = conv.source_life(session_id).as_deref() == Some(&*life);
    let conv = &conv.from_source(session_id, &life);
    // The chat was not read from this file so far, but by a headless Pi of
    // this session: what the file held at the launch is in the chat.
    let mut in_chat_until =
        launched_at.filter(|launch| !read_before && is_older(conv, session_id, *launch));
    if in_chat_until.is_some_and(|launch| began_at(path) >= Some(launch)) {
        conv.push(session_id, vec![lost_memory()]);
    }
    let mut cur_mode = SessionMode::Input;
    // Pi reports usage per assistant message, so fold additively (sum across the
    // session) rather than by max, which would under-report multi-message totals.
    let mut acc = UsageAcc::new();
    acc.additive();
    let mut offset: u64 = 0;
    // The beginning of a line whose end is not written yet, which may stop
    // inside a character.
    let mut line = Vec::new();
    // What the file already holds is the past.
    let is_past = !is_new || launched_at.is_none() || began_at(path) < launched_at;
    let mut history = is_past.then(|| store.reading_back(session_id));
    let mut is_caught_up = false;
    // What was wrong with the last turn, and when the file last grew.
    let mut fell: Option<(AgentUpdate, tokio::time::Instant)> = None;
    loop {
        if store.get(session_id).is_none() {
            break;
        }
        let last = *over.borrow();
        let Ok(mut file) = tokio::fs::File::open(path).await else {
            break;
        };
        let len = file.metadata().await.map(|m| m.len()).unwrap_or(offset);
        if len > offset {
            file.seek(std::io::SeekFrom::Start(offset)).await?;
            let mut reader = BufReader::new(file);
            let mut take_in = |value: &Value| {
                if let Some(past) = history.as_ref().filter(|_| value.is_object()) {
                    past.entry(value);
                }
                let mut updates = translate_session_entry(value);
                let at = value["timestamp"].as_str().map(str::to_owned);
                let ms = row_timestamp_ms(value);
                updates.retain(|update| {
                    !matches!(update, AgentUpdate::UserText(text) if lock(sent).took(text, ms))
                });
                if let Some(until) = in_chat_until {
                    if ms < Some(until) {
                        updates.retain(|update| matches!(update, AgentUpdate::Usage { .. }));
                        apply_updates(store, conv, session_id, updates, &mut cur_mode, &mut acc);
                        conv.skip(1);
                        return;
                    }
                    in_chat_until = None;
                }
                let message = &value["message"];
                let why = match (value["type"].as_str(), message["role"].as_str()) {
                    _ if history.is_some() => None,
                    (Some("message"), Some("assistant")) => fell_short(message),
                    (Some("message"), Some("user")) => None,
                    _ => fell.take().map(|(why, _)| why),
                };
                // Pi may try again: the turn is not over before it gives up.
                if why.is_some() {
                    updates.retain(|update| !matches!(update, AgentUpdate::Idle));
                }
                fell = why.map(|why| (why, tokio::time::Instant::now()));
                conv.begin(Step::Said);
                conv.happened_at(at);
                if !updates.is_empty() {
                    apply_updates(store, conv, session_id, updates, &mut cur_mode, &mut acc);
                }
                conv.end();
            };
            let mut put = |lines: &[Value], before: Option<&str>| {
                let mut show = || lines.iter().for_each(&mut take_in);
                match before {
                    Some(_) if lines.is_empty() => {}
                    Some(message) => conv.before_message(session_id, message, show),
                    None => show(),
                }
            };
            // What an earlier engine did not get to see, and the message that
            // was sent after it and is in the chat already.
            let (mut missed, mut later) = (Vec::new(), None);
            loop {
                let n = reader.read_until(b'\n', &mut line).await?;
                offset += n as u64;
                if line.last() != Some(&b'\n') {
                    break;
                }
                let value = serde_json::from_slice::<Value>(&line).unwrap_or_default();
                line.clear();
                let sent_after = || Some(lock(sent).after(row_timestamp_ms(&value))?.to_owned());
                let is_missed = !is_caught_up && !conv.has_record(missed.len());
                let before = is_missed.then(sent_after).flatten();
                if before != later {
                    put(&missed, later.as_deref());
                    missed.clear();
                    later = before;
                }
                if later.is_some() {
                    missed.push(value);
                } else {
                    put(&[value], None);
                }
            }
            put(&missed, later.as_deref());
        }
        let gives_up = match *at_work.borrow() {
            Some(true) => None,
            _ if last => Some(std::time::Duration::ZERO),
            Some(false) => Some(RESTS_AFTER),
            None => Some(GIVES_UP_AFTER),
        };
        let is_up = |at: &tokio::time::Instant| gives_up.is_some_and(|after| at.elapsed() >= after);
        if let Some((why, _)) = fell.take_if(|(_, at)| is_up(at)) {
            gave_up(store, conv, session_id, why, &mut cur_mode, &mut acc);
        }
        history = None;
        if !std::mem::replace(&mut is_caught_up, true) {
            conv.caught_up();
            if let Some(is_read) = is_read {
                is_read.send_replace(true);
            }
        }
        if last {
            break;
        }
        tokio::select! {
            () = tokio::time::sleep(std::time::Duration::from_millis(300)) => {}
            changed = over.changed() => if changed.is_err() { break },
        }
    }
    Ok(cur_mode)
}

fn lock(sent: &Mutex<Sent>) -> std::sync::MutexGuard<'_, Sent> {
    sent.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Put messages for the terminal into the chat, those that are not there.
fn show_sent(conv: &ConversationStore, session_id: &str, sent: &[Typed]) {
    let (_, items) = conv.snapshot(session_id).unwrap_or_default();
    let held = |id: &str| items.iter().any(|item| item.message_id() == Some(id));
    let lacking = sent.iter().filter(|message| !held(&message.id));
    let items = lacking.map(|message| ConversationItem::UserMessage {
        text: message.text.clone(),
        uuid: None,
        receipt_uuid: None,
        message_id: Some(message.id.clone()),
        timestamp: rfc3339_of_ms(message.at),
    });
    conv.push(session_id, items.collect());
}

/// Argv for the hybrid's native TUI: pinned to our canonical session id, plus
/// the AskUserQuestion extension when available (`-e` loads pre-trust in every
/// mode and keeps the per-session URL out of shared config).
fn tui_argv(
    bin: &str,
    session_id: &str,
    model: Option<&str>,
    ask_ext: Option<&std::path::Path>,
) -> Vec<String> {
    let mut argv = vec![
        bin.to_string(),
        "--session-id".to_string(),
        session_id.to_string(),
    ];
    if let Some(m) = model {
        argv.push("--model".to_string());
        argv.push(m.to_string());
    }
    if let Some(ext) = ask_ext {
        argv.push("-e".to_string());
        argv.push(ext.display().to_string());
    }
    argv
}

/// How long a Pi that sets no title is given to start.
const START_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// How Pi tells its terminal what it does, when asked to by [`STATUS_ENV`]
/// (the Program Status Protocol, OSC 7501; not every version does).
const STATUS: &[u8] = b"\x1b]7501;state=";
const STATUS_ENV: &str = "PI_PROGRAM_STATUS";

/// Keep `at_work` at whether Pi is, as the `output` of its TUI says. A wait
/// before it tries again, a compaction and a question to the user are work.
/// `None` while it has not said.
async fn follow_status(
    output: Option<broadcast::Receiver<Vec<u8>>>,
    at_work: tokio::sync::watch::Sender<Option<bool>>,
) {
    let Some(mut output) = output else { return };
    let mut shown = Vec::new();
    loop {
        match output.recv().await {
            Ok(chunk) => shown.extend(chunk),
            Err(broadcast::error::RecvError::Lagged(_)) => {
                shown.clear();
                at_work.send_replace(None);
                continue;
            }
            Err(broadcast::error::RecvError::Closed) => return,
        }
        let mut read = shown.len().saturating_sub(STATUS.len() - 1);
        let mut from = 0;
        while let Some(at) = find(&shown[from..], STATUS) {
            let state = from + at + STATUS.len();
            let Some(len) = (shown[state..].iter()).position(|byte| !byte.is_ascii_lowercase())
            else {
                // Its end is in the next chunk.
                read = from + at;
                break;
            };
            let is_working = matches!(&shown[state..state + len], b"working" | b"blocked");
            at_work.send_replace(Some(is_working));
            from = state + len;
            read = read.max(from);
        }
        shown.drain(..read);
    }
}

/// Hybrid driver: native Pi TUI in a PTY (Term view) pinned to our session id,
/// GUI driven by tailing the session JSONL it writes. GUI prompts are pasted
/// into the TUI (bracketed paste, like the codex rollout fallback) and shown at
/// once; the file tail leaves out their echo ([`Sent`]). Approvals happen
/// in the Term. No structural interrupt either — pi's `abort` only exists on
/// the `--mode rpc` stdio channel, which the TUI doesn't have — but the PTY
/// Ctrl-C pump already covers interrupts here (the same capability cliff as
/// codex's rollout fallback).
#[allow(clippy::too_many_arguments)]
async fn run_tui_session(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    cwd: &str,
    model: Option<String>,
    bin: &str,
    ask_ext: Option<&std::path::Path>,
    reattached: Option<LeftTui>,
    // When it was started, as far as is known.
    launched_at: Option<i64>,
) -> anyhow::Result<()> {
    let output = store.subscribe_bytes(session_id);
    let (work_tx, at_work) = tokio::sync::watch::channel(None);
    tokio::spawn(follow_status(store.subscribe_bytes(session_id), work_tx));
    let is_new = reattached.is_none();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    store.register_managed_input(session_id, tx);
    // What a later engine needs to drive the TUI, which outlives this one
    // under a shim.
    let mut config = RpcConfig {
        session_id: session_id.to_string(),
        cwd: cwd.to_string(),
        model: model.clone(),
        bin: bin.to_string(),
        yolo: false,
        facade: Facade::default(),
        // Its file tells.
        used: Used::default(),
        ask_ext: ask_ext.map(std::path::Path::to_path_buf),
        launched_at,
        sent: Vec::new(),
        stint: String::new(),
    };
    let mut sent = Sent::default();
    let mut dropped = 0;
    // The chat may lack some of an earlier conversation. That goes first: a
    // message is shown and typed only then.
    let (read_tx, mut reading) =
        tokio::sync::watch::channel(session_file(session_id, cwd).is_none());
    let read = reading.clone();
    // Also when the file cannot be read.
    let is_read = || *read.borrow() || read.has_changed().is_err();
    let mut held: Vec<Typed> = Vec::new();
    let tui = match reattached {
        Some(left) => {
            super::wire_attach_pty(store, session_id, left.tui.clone(), None, left.replay)
                .context("rewiring pi TUI")?;
            show_sent(conv, session_id, &left.sent);
            let _ = left.replayed.send(());
            sent = Sent::of(left.sent);
            if left.tui.stint_before() != Some(left.stint) {
                dropped = sent.drop_untyped();
            }
            left.tui
        }
        None => {
            let argv = tui_argv(bin, session_id, model.as_deref(), ask_ext);
            // Nothing else: pi is not a profile harness — see the opencode note.
            let env = [(STATUS_ENV.to_owned(), "1".to_owned())].into();
            let tui = super::spawn_attach_pty_with(
                store,
                session_id,
                &argv,
                cwd,
                &env,
                None,
                Some(&config.engine("tui")),
            );
            match tui.context("spawning pi TUI") {
                Ok(tui) => tui,
                Err(error) => {
                    super::failed_to_start(store, conv, session_id, "Pi", &error, rx).await;
                    return Err(error);
                }
            }
        }
    };
    if let Some(notice) = super::never_got("Pi", dropped) {
        super::say(conv, session_id, notice);
    }
    config.stint = tui.stint();
    config.keep(&tui, &mut sent);

    // Ready for input as soon as the TUI is up (mode-gates the GUI composer).
    store.set_managed_mode(
        session_id,
        SessionMode::Input,
        PendingWrite::Resolve(PendingOwner::Primary),
    );

    // Drive the GUI from the session file (background; best-effort).
    let (over, mut is_over) = tokio::sync::watch::channel(false);
    let sent = Arc::new(Mutex::new(sent));
    let tail = {
        let sent = sent.clone();
        let store = store.clone();
        let conv = conv.clone();
        let sid = session_id.to_string();
        let cwd = cwd.to_string();
        tokio::spawn(async move {
            let found = tokio::select! {
                found = discover_session_file(&store, &sid, &cwd) => found,
                _ = is_over.changed() => session_file(&sid, &cwd),
            };
            let Some(path) = found else {
                tracing::warn!(session = %sid, "pi session file not found; GUI view will stay empty");
                return;
            };
            tracing::info!(session = %sid, path = %path.display(), "tailing pi session file");
            let tailed = tail_session_file(
                &store,
                &conv,
                &sid,
                &path,
                launched_at,
                is_new,
                &at_work,
                &sent,
                Some(&read_tx),
                is_over,
            );
            if let Err(err) = tailed.await {
                tracing::warn!(?err, session = %sid, "pi session tail ended with error");
            }
        })
    };

    // Approvals happen in the Term in this mode; accept and drop decisions so a
    // stray /approve can't wedge the caller.
    let (dtx, mut drx) = mpsc::unbounded_channel::<crate::session::ManagedDecision>();
    store.register_managed_decision(session_id, dtx);
    let mut tui_check = tokio::time::interval(std::time::Duration::from_secs(2));
    // One that an earlier engine left, and whose title is long off the end of
    // its output, is up.
    let now = crate::session::prompt_cache::now_ms();
    let age = launched_at.map_or(START_LIMIT, |at| {
        std::time::Duration::from_millis(u64::try_from(now - at).unwrap_or(0))
    });
    let ready = async {
        match output {
            Some(output) => {
                let left = START_LIMIT.saturating_sub(age);
                let titled = tokio::time::timeout(left, started(output)).await;
                titled.is_ok() || left.is_zero()
            }
            None => true,
        }
    };
    let slow = tokio::time::sleep(super::SLOW_START);
    tokio::pin!(ready, slow);
    let (mut is_ready, mut is_slow) = (false, false);
    // Of what waits for the TUI to be up.
    let mut mode = SessionMode::Input;
    if lock(&sent).is_waiting() {
        note_user_send(store, session_id, &mut mode);
    }

    let mut typing = tokio::time::interval(std::time::Duration::from_millis(50));
    loop {
        tokio::select! {
            () = async { drop(reading.wait_for(|read| *read).await) }, if !held.is_empty() => {
                show_sent(conv, session_id, &std::mem::take(&mut held));
            }
            _ = typing.tick(), if is_ready && held.is_empty() && lock(&sent).is_waiting() => {
                type_next(&tui, &mut config, &sent).await;
            }
            titled = &mut ready, if !is_ready => {
                is_ready = true;
                if lock(&sent).is_waiting() {
                    if !titled {
                        show_sent(conv, session_id, &std::mem::take(&mut held));
                        super::say(conv, session_id, super::unready("Pi"));
                    }
                    // Whether Pi took it shows in its file, or never: it says
                    // nothing of a command either.
                    if !titled || !lock(&sent).is_for_agent() {
                        set_mode(store, session_id, SessionMode::Input, PendingWrite::Keep, &mut mode);
                    }
                }
            }
            () = &mut slow, if !is_slow && !is_ready => {
                is_slow = true;
                if lock(&sent).is_waiting() {
                    show_sent(conv, session_id, &std::mem::take(&mut held));
                    super::say(conv, session_id, super::still_starting("Pi"));
                }
            }
            msg = rx.recv() => match msg {
                Some(text) => {
                    let message = lock(&sent).add(text).clone();
                    if !is_ready {
                        note_user_send(store, session_id, &mut mode);
                    }
                    held.push(message);
                    if !(is_ready && is_read() && type_next(&tui, &mut config, &sent).await) {
                        config.keep(&tui, &mut lock(&sent));
                    }
                    if is_read() {
                        show_sent(conv, session_id, &std::mem::take(&mut held));
                    }
                }
                None => break, // managed input dropped → terminated
            },
            decision = drx.recv() => match decision {
                Some(_) => {} // approvals live in the Term here
                None => break,
            },
            _ = tui_check.tick() => {
                if crate::wrapper::pty::has_exited(&tui) {
                    tracing::info!(session = %session_id, "pi TUI exited; tearing down session");
                    break;
                }
            },
        }
    }

    store.is_ending(session_id);
    let _ = crate::wrapper::pty::signal_child(&tui, crate::protocol::Signal::Sigkill);
    // The chat takes the last of the file before the session ends, and a next
    // life of it never has two readers.
    let _ = over.send(true);
    let _ = tokio::time::timeout(RPC_EXIT_GRACE, tail).await;
    for text in super::left_in(&mut rx) {
        held.push(lock(&sent).add(text).clone());
    }
    show_sent(conv, session_id, &held);
    let unread = lock(&sent).unread();
    if let Some(notice) = super::stopped_before("Pi", unread) {
        super::say(conv, session_id, notice);
    }
    // Its file is not read again before the next life of the session.
    super::save_chat(conv, session_id).await;
    Ok(())
}

/// Type the next message, if its time has come, and submit it: a bracketed
/// paste and Enter.
async fn type_next(
    tui: &crate::wrapper::pty::PtyHandle,
    config: &mut RpcConfig,
    sent: &Mutex<Sent>,
) -> bool {
    let text = {
        let mut sent = lock(sent);
        let Some(text) = sent.next() else {
            return false;
        };
        // On the record first: none is typed twice.
        config.keep(tui, &mut sent);
        text
    };
    let body = text.trim_end_matches(['\r', '\n']);
    let mut bytes = b"\x1b[200~".to_vec();
    bytes.extend_from_slice(body.as_bytes());
    bytes.extend_from_slice(b"\x1b[201~\r");
    let _ = crate::wrapper::pty::write_bytes(tui, &bytes).await;
    true
}

/// A TUI an earlier engine left under a shim, the end of its output, and what
/// was on its record ([`RpcConfig`]).
struct LeftTui {
    tui: Arc<crate::wrapper::pty::PtyHandle>,
    replay: Vec<u8>,
    sent: Vec<Typed>,
    stint: String,
    /// Told once the chat has those.
    replayed: tokio::sync::oneshot::Sender<()>,
}

/// A headless (`--mode rpc`) Pi session's launch configuration, serialized
/// beside its agent shim so a later engine can drive the same process.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct RpcConfig {
    session_id: String,
    cwd: String,
    model: Option<String>,
    bin: String,
    yolo: bool,
    facade: Facade,
    /// What the session used in its earlier lives.
    #[serde(default)]
    used: Used,
    ask_ext: Option<std::path::PathBuf>,
    /// When it was launched, in milliseconds.
    #[serde(default)]
    launched_at: Option<i64>,
    /// Messages for the TUI, and when that was so
    /// ([`crate::agent_shim::AgentProcess::stint`]).
    #[serde(default)]
    sent: Vec<Typed>,
    #[serde(default)]
    stint: String,
}

impl RpcConfig {
    fn engine(&self, transport: &str) -> EngineRecord {
        EngineRecord {
            session_id: self.session_id.clone(),
            provider: "pi".into(),
            transport: transport.into(),
            config: serde_json::to_value(self).unwrap_or_default(),
        }
    }

    /// Record what the TUI was `sent`.
    fn keep(&mut self, tui: &crate::wrapper::pty::PtyHandle, sent: &mut Sent) {
        self.sent = sent.kept();
        tui.update_record(&self.engine("tui"));
    }
}

async fn run_session(
    store: &SessionStore,
    conv: &ConversationStore,
    cfg: &RpcConfig,
) -> anyhow::Result<()> {
    let (session_id, bin) = (cfg.session_id.as_str(), cfg.bin.as_str());
    // Pi keeps the conversation under our id, as with the TUI, and goes on
    // with it: it was given its instructions then.
    let goes_on = session_file(session_id, &cfg.cwd).is_some();
    let mut cfg = cfg.clone();
    if goes_on {
        cfg.facade.instructions = None;
    }
    let cfg = &cfg;

    let mut cmd = Command::new(bin);
    cmd.arg("--mode")
        .arg("rpc")
        .arg("--session-id")
        .arg(session_id);
    if let Some(m) = &cfg.model {
        cmd.arg("--model").arg(m);
    }
    // Workspacer's tools, questions and approvals: a generated extension. `-e`
    // loads it pre-trust and in RPC mode too (see EXTENSION_TEMPLATE).
    if let Some(ext) = &cfg.ask_ext {
        cmd.arg("-e").arg(ext);
    }
    cmd.current_dir(&cfg.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .scrub_host_authority()
        .no_console_window();
    let agent = AgentProcess::spawn(&mut cmd, Some(&cfg.engine("rpc"))).await;
    let agent = match agent.with_context(|| format!("spawning `{bin} --mode rpc`")) {
        Ok(agent) => agent,
        Err(error) => {
            let (tx, rx) = mpsc::unbounded_channel();
            store.register_managed_input(session_id, tx);
            super::failed_to_start(store, conv, session_id, "Pi", &error, rx).await;
            return Err(error);
        }
    };
    drive(store, conv, cfg, agent, Start::Launched { goes_on }).await
}

/// Pick up a headless Pi a previous engine left running under an agent
/// shim: revive the session row, reconnect, and replay the journal (the
/// conversation, mode, usage and parked dialogs) before going live.
pub fn reattach_session(
    store: SessionStore,
    conv: ConversationStore,
    found: crate::agent_shim::Found,
) -> tokio::sync::oneshot::Receiver<()> {
    let (replayed, done) = tokio::sync::oneshot::channel();
    let cfg: RpcConfig = match serde_json::from_value(found.record.config.clone()) {
        Ok(cfg) => cfg,
        Err(error) => {
            tracing::warn!(dir = %found.dir.display(), %error, "agent shim record unreadable; leaving it");
            return done;
        }
    };
    tokio::spawn(async move {
        let session_id = cfg.session_id.clone();
        store.register_managed(&session_id, &cfg.cwd, "pi");
        store.set_transport(&session_id, crate::session::state::Transport::Stream);
        let generation = store.claim_generation(&session_id);
        let result = match crate::agent_shim::attach(&found).await {
            Ok((agent, records)) => {
                let start = Start::PickedUp { records, replayed };
                drive(&store, &conv, &cfg, agent, start).await
            }
            Err(error) => Err(error),
        };
        if let Err(err) = result {
            tracing::warn!(?err, session = %session_id, "pi reattach ended with error");
        }
        if let Some(path) = &cfg.ask_ext {
            let _ = std::fs::remove_file(path);
        }
        if store.deregister_managed(&session_id, generation) {
            conv.forget(&session_id);
        }
    });
    done
}

/// Pick up a hybrid Pi whose TUI a previous engine left running under an
/// agent shim: its screen comes back into the pane and the session file is
/// tailed again from the start, which rebuilds the conversation.
pub fn reattach_tui_session(
    store: SessionStore,
    conv: ConversationStore,
    found: crate::agent_shim::Found,
) -> tokio::sync::oneshot::Receiver<()> {
    let (replayed, done) = tokio::sync::oneshot::channel();
    let cfg: RpcConfig = match serde_json::from_value(found.record.config.clone()) {
        Ok(cfg) => cfg,
        Err(error) => {
            tracing::warn!(dir = %found.dir.display(), %error, "agent shim record unreadable; leaving it");
            return done;
        }
    };
    tokio::spawn(async move {
        let session_id = cfg.session_id.clone();
        store.register_managed(&session_id, &cfg.cwd, "pi");
        store.set_transport(&session_id, crate::session::state::Transport::Pty);
        let generation = store.claim_generation(&session_id);
        if found.dead {
            last_words(&store, &conv, &cfg).await;
            found.discard();
            let _ = replayed.send(());
            conv.forget(&session_id);
            return;
        }
        let result = match super::reattach_pty(&found).await {
            Ok((tui, replay)) => {
                run_tui_session(
                    &store,
                    &conv,
                    &session_id,
                    &cfg.cwd,
                    cfg.model.clone(),
                    &cfg.bin,
                    cfg.ask_ext.as_deref(),
                    Some(LeftTui {
                        tui,
                        replay,
                        sent: cfg.sent.clone(),
                        stint: cfg.stint.clone(),
                        replayed,
                    }),
                    cfg.launched_at,
                )
                .await
            }
            Err(error) => Err(error),
        };
        if let Err(err) = result {
            tracing::warn!(?err, session = %session_id, "pi TUI reattach ended with error");
        }
        if let Some(path) = &cfg.ask_ext {
            let _ = std::fs::remove_file(path);
        }
        if store.deregister_managed(&session_id, generation) {
            conv.forget(&session_id);
        }
    });
    done
}

/// Take in the end of a TUI that died together with its shim: what its file
/// holds, and that it never got the rest.
async fn last_words(store: &SessionStore, conv: &ConversationStore, cfg: &RpcConfig) {
    let session_id = cfg.session_id.as_str();
    show_sent(conv, session_id, &cfg.sent);
    let sent = Mutex::new(Sent::of(cfg.sent.clone()));
    if let Some(path) = session_file(session_id, &cfg.cwd) {
        let (_, over) = tokio::sync::watch::channel(true);
        let (_, at_work) = tokio::sync::watch::channel(None);
        let tail = tail_session_file(
            store,
            conv,
            session_id,
            &path,
            cfg.launched_at,
            false,
            &at_work,
            &sent,
            None,
            over,
        );
        if matches!(tail.await, Ok(mode) if mode != SessionMode::Input) {
            super::say(conv, session_id, super::CUT_OFF.into());
        }
    }
    if let Some(notice) = super::stopped_before("Pi", lock(&sent).unread()) {
        super::say(conv, session_id, notice);
    }
    super::save_chat(conv, session_id).await;
}

/// How long Pi gets to exit once its stdin closes before it is stopped.
const RPC_EXIT_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// How a headless Pi came to be driven.
enum Start {
    /// `goes_on`: with a conversation it knows.
    Launched { goes_on: bool },
    /// An earlier engine left it: what it said and was told so far, and whom
    /// to tell once that is taken in.
    PickedUp {
        records: Vec<Record>,
        replayed: tokio::sync::oneshot::Sender<()>,
    },
}

async fn drive(
    store: &SessionStore,
    conv: &ConversationStore,
    cfg: &RpcConfig,
    mut agent: AgentProcess,
    start: Start,
) -> anyhow::Result<()> {
    let session_id = cfg.session_id.as_str();
    let conv = &conv.from_source(session_id, &agent.life());
    let yolo = cfg.yolo;
    let io = agent.take_io()?;
    let mut stdin: Box<dyn AsyncWrite + Send + Unpin> = io.stdin;
    let stdout = io.stdout;
    // Pi requires splitting on LF only; tokio's line reader does exactly that
    // (and trims a trailing CR), never on U+2028/U+2029 — safe per its spec.
    let mut lines = BufReader::new(stdout).lines();

    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    store.register_managed_input(session_id, tx);
    let (dtx, mut drx) = mpsc::unbounded_channel::<crate::session::ManagedDecision>();
    store.register_managed_decision(session_id, dtx);
    // Live model switch (POST /sessions/:id/model): Pi's RPC applies it mid-session
    // via `set_model`, so subsequent turns use the new model. The stdin is ready
    // the instant the process is up and this loop owns it, so there's no boot-join
    // race like codex's — a switch is simply written when it arrives. NOTE: the
    // hybrid TUI path (`run_tui_session`, the default non-supervisor session) has
    // no RPC channel and registers none of this, so it 409s and falls back to a
    // restart — the capability cliff `providerCaps.pi` documents.
    let (mtx, mut mrx) = mpsc::unbounded_channel::<ModelSwitch>();
    store.register_managed_model_switch(session_id, mtx);
    // Structural interrupt (POST /sessions/:id/signal SIGINT): pi's RPC has a
    // first-class `abort` that stops the current agent run and keeps the
    // session alive — same semantics as codex's `turn/interrupt` — and it is
    // the ONLY interrupt this path has at all: `--mode rpc` runs without a PTY,
    // so with no channel registered a SIGINT would 404 and a runaway turn could
    // only be killed whole. Pi reports the outcome on the stream itself (an
    // `error` with reason "aborted", then `agent_end` flips us back to Input),
    // so nothing to update locally when one fires.
    let (itx, mut irx) = mpsc::unbounded_channel::<()>();
    store.register_managed_interrupt(session_id, itx);
    // Approval policy, live-switchable via `/permission-mode`: the adapter answers
    // every `extension_ui_request` dialog, so flipping this flag changes whether
    // the next one auto-accepts. Only a session started to ask has the
    // extension that does (see EXTENSION_TEMPLATE), so yolo→ask needs a restart.
    let yolo_live = Arc::new(AtomicBool::new(yolo));
    store.register_managed_yolo(session_id, yolo_live.clone(), yolo);

    let mut cur_mode = SessionMode::Input;
    // Pi reports usage per assistant message, so fold additively (sum across the
    // session) rather than by max, which would under-report multi-message totals.
    let mut acc = UsageAcc::new();
    acc.additive();
    acc.count_on_from(cfg.used.clone());
    // Extension UI requests awaiting the user's decision (non-YOLO), FIFO. We park
    // each whole request so we can echo its `id` + `method` in the reply; a queue
    // (not one slot) so concurrent requests don't drop each other and stall.
    let mut pending_approvals: std::collections::VecDeque<Value> =
        std::collections::VecDeque::new();
    let mut turn = Turn::default();
    // Role instructions to prepend to the first turn only (supervisors).
    let mut pending_instructions: Option<String> = cfg.facade.instructions.clone();
    let mut unread = 0;

    match start {
        Start::Launched { goes_on } => {
            if !goes_on && conv.had_messages() {
                conv.push(session_id, vec![lost_memory()]);
            }
        }
        Start::PickedUp { records, replayed } => {
            replay_journal(
                records,
                store,
                conv,
                session_id,
                &mut stdin,
                &mut cur_mode,
                &mut acc,
                &yolo_live,
                &mut pending_approvals,
                &mut turn,
                &mut pending_instructions,
                &mut unread,
            )
            .await?;
            conv.caught_up();
            tracing::info!(session = %session_id, "pi: reattached and replayed the shim journal");
            let _ = replayed.send(());
        }
    }

    let mut turns = super::yielding::Yielding::new();
    let mut has_exited = false;
    loop {
        turns.let_others().await;
        tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(line)) => {
                    conv.begin(Step::Said);
                    if let Ok(value) = serde_json::from_str::<Value>(&line) {
                        if turn.lost_its_role(&value) {
                            pending_instructions = cfg.facade.instructions.clone();
                        }
                        unread -= usize::from(unread > 0 && takes_message(&value));
                        handle_message(
                            &value, store, conv, session_id, &mut stdin,
                            &mut cur_mode, &mut acc, &yolo_live, &mut pending_approvals,
                            &mut turn,
                        ).await;
                    }
                    conv.end();
                }
                Ok(None) => {
                    has_exited = true;
                    break; // stdout closed → process gone
                }
                Err(err) => return Err(err.into()),
            },
            msg = rx.recv() => match msg {
                Some(text) => {
                    // Echo the user's message verbatim, but prepend the role
                    // instructions (once) to what's actually sent to the agent.
                    conv.begin(Step::Sent);
                    turn.give_up(store, conv, session_id, &mut cur_mode, &mut acc, &pending_approvals);
                    conv.push(session_id, vec![user_message(&text)]);
                    let sent = match pending_instructions.take() {
                        Some(instr) => format!("{instr}\n\n{text}"),
                        None => text,
                    };
                    note_user_send(store, session_id, &mut cur_mode);
                    unread += usize::from(waits_for_agent(&sent));
                    let _ = write_msg(&mut stdin, &prompt(&sent)).await;
                    conv.end();
                }
                None => break, // managed input dropped → terminated
            },
            decision = drx.recv() => match decision {
                Some(crate::session::ManagedDecision { approve, request_id, .. }) => {
                    if let Some(req) = resolve_dialog(
                        store,
                        conv,
                        session_id,
                        &mut cur_mode,
                        &mut acc,
                        &mut pending_approvals,
                        request_id.as_deref(),
                    ) {
                        let _ = respond_ui(&mut stdin, &req, approve).await;
                        turn.is_answered(
                            store, conv, session_id, &mut cur_mode, &mut acc,
                            &pending_approvals,
                        );
                    }
                }
                None => break,
            },
            intr = irx.recv() => match intr {
                Some(()) => {
                    // Idempotent and safe when idle: pi acks with a plain
                    // `response` (dropped by handle_message) either way.
                    let _ = write_msg(&mut stdin, &json!({ "type": "abort" })).await;
                }
                None => break,
            },
            switch = mrx.recv() => match switch {
                Some(sw) => {
                    // Pi has thinking levels, not an "effort" knob, so effort is
                    // ignored (providerCaps.pi has no effort control). Send the
                    // model change and reflect it on the status line right away —
                    // the `set_model` response is a plain ack we don't translate.
                    if let Some(m) = sw.model {
                        if let Some(cmd) = set_model_msg(&m) {
                            let _ = write_msg(&mut stdin, &cmd).await;
                            apply_updates(
                                store, conv, session_id,
                                vec![AgentUpdate::Usage {
                                    model: Some(m),
                                    input_tokens: None,
                                    output_tokens: None,
                                    cached_input_tokens: None,
                                    cost_usd: None,
                                    context_tokens: None,
                                    context_window: None,
                                }],
                                &mut cur_mode, &mut acc,
                            );
                        }
                    }
                }
                None => break,
            },
            () = until(turn.waits_until()), if cur_mode != SessionMode::Approval => {
                turn.give_up(store, conv, session_id, &mut cur_mode, &mut acc, &pending_approvals);
            }
            _ = agent.exited() => {
                tracing::info!(session = %session_id, "pi rpc exited");
                has_exited = true;
                // What it said last may not be read yet. Something it left
                // running can hold the pipe open.
                while let Ok(Ok(Some(line))) =
                    tokio::time::timeout(RPC_EXIT_GRACE, lines.next_line()).await
                {
                    conv.begin(Step::Said);
                    if let Ok(value) = serde_json::from_str::<Value>(&line) {
                        unread -= usize::from(unread > 0 && takes_message(&value));
                        handle_message(
                            &value, store, conv, session_id, &mut stdin,
                            &mut cur_mode, &mut acc, &yolo_live, &mut pending_approvals,
                            &mut turn,
                        ).await;
                    }
                    conv.end();
                }
                break;
            }
        }
    }

    drop(stdin);
    if has_exited || agent.is_gone() {
        // It will not say so any more.
        turn.settles = false;
        pending_approvals.clear();
        turn.give_up(
            store,
            conv,
            session_id,
            &mut cur_mode,
            &mut acc,
            &pending_approvals,
        );
    }
    if agent.is_gone() && cur_mode != SessionMode::Input {
        let cut_off = super::cut_off(conv, session_id);
        apply_updates(
            store,
            conv,
            session_id,
            cut_off.into_iter().collect(),
            &mut cur_mode,
            &mut acc,
        );
    }
    for text in super::left_in(&mut rx) {
        conv.push(session_id, vec![user_message(&text)]);
        unread += 1;
    }
    if let Some(notice) = super::stopped_before("Pi", unread) {
        super::say(conv, session_id, notice);
    }
    // Before its journal goes.
    super::save_chat(conv, session_id).await;
    store.said_last_words(session_id);
    let _ = agent.shutdown(RPC_EXIT_GRACE).await;
    Ok(())
}

/// A message for Pi: one sent while it works reaches it after its present
/// step. (Without a `streamingBehavior` it would be refused then.)
fn prompt(message: &str) -> Value {
    json!({ "type": "prompt", "message": message, "streamingBehavior": "steer" })
}

/// Whether Pi says so when the agent takes `sent` in. An extension's command
/// never reaches the agent.
fn waits_for_agent(sent: &str) -> bool {
    !sent.starts_with('/')
}

/// Whether the agent takes in the next message of the user's, or refuses it.
fn takes_message(event: &Value) -> bool {
    let is_users = event["type"] == "message_start" && event["message"]["role"] == "user";
    is_users || refused(event).is_some()
}

/// Why Pi did not take a prompt, as without an API key. Nothing else comes of
/// that prompt.
fn refused(event: &Value) -> Option<&str> {
    let is_no = event["type"] == "response" && event["success"] == false;
    (is_no && event["command"] == "prompt")
        .then(|| event["error"].as_str().unwrap_or("it refused the message"))
}

fn user_message(text: &str) -> ConversationItem {
    ConversationItem::UserMessage {
        text: text.to_owned(),
        uuid: None,
        receipt_uuid: None,
        message_id: None,
        timestamp: now_rfc3339(),
    }
}

/// When the message Pi speaks of in `event` was made.
fn message_time(event: &Value, role: Option<&str>) -> Option<String> {
    let message = event.get("message")?;
    if role.is_some_and(|role| message["role"] != role) {
        return None;
    }
    rfc3339_of_ms(message["timestamp"].as_i64()?)
}

/// Rebuild the loop's state from a reattached shim's journal. What Pi wrote
/// goes through [`handle_message`] as it did live, but its writes (a yolo
/// auto-accept) are captured: the agent already has those. What the previous
/// engine wrote is folded in: a prompt shows in the conversation (and means
/// the role instructions went out), an answered dialog is unparked, a model
/// switch shows. An auto-accept the previous engine never sent goes out now.
#[allow(clippy::too_many_arguments)]
async fn replay_journal<W: AsyncWrite + Unpin + ?Sized>(
    records: Vec<Record>,
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    stdin: &mut W,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    yolo: &AtomicBool,
    pending_approvals: &mut std::collections::VecDeque<Value>,
    turn: &mut Turn,
    pending_instructions: &mut Option<String>,
    unread: &mut usize,
) -> anyhow::Result<()> {
    let instructions = pending_instructions.clone();
    let mut capture = crate::agent_shim::Capture::default();
    let mut answered = std::collections::HashSet::new();
    let lines: Vec<(Stream, Value)> = crate::agent_shim::journal_lines(records)
        .into_iter()
        .map(|(stream, line)| (stream, serde_json::from_slice(&line).unwrap_or_default()))
        .collect();
    // Pi says when each message was made, and only that.
    let mut at = None;
    for (ix, (stream, value)) in lines.iter().enumerate() {
        if *stream != Stream::Stdin {
            at = message_time(value, None).or(at);
            conv.begin(Step::Said);
            conv.happened_at(at.clone());
            *unread -= usize::from(*unread > 0 && takes_message(value));
            if turn.lost_its_role(value) {
                pending_instructions.clone_from(&instructions);
            }
            handle_message(
                value,
                store,
                conv,
                session_id,
                &mut capture,
                cur_mode,
                acc,
                yolo,
                pending_approvals,
                turn,
            )
            .await;
            conv.end();
            continue;
        }
        match value.get("type").and_then(Value::as_str) {
            Some("prompt") => {
                let sent = value.get("message").and_then(Value::as_str).unwrap_or("");
                *unread += usize::from(waits_for_agent(sent));
                let text = match pending_instructions.take() {
                    Some(instructions) => sent
                        .strip_prefix(&format!("{instructions}\n\n"))
                        .unwrap_or(sent),
                    None => sent,
                };
                let taken = lines[ix..].iter().find_map(|(stream, event)| {
                    (*stream == Stream::Stdout).then(|| message_time(event, Some("user")))?
                });
                conv.begin(Step::Sent);
                conv.happened_at(taken);
                turn.give_up(store, conv, session_id, cur_mode, acc, pending_approvals);
                conv.push(session_id, vec![user_message(text)]);
                conv.end();
                note_user_send(store, session_id, cur_mode);
            }
            Some("extension_ui_response") => {
                let id = value.get("id").cloned().unwrap_or(Value::Null);
                answered.insert(id.to_string());
                let was_head = pending_approvals.front().and_then(|r| r.get("id")) == Some(&id);
                pending_approvals.retain(|request| request.get("id") != Some(&id));
                if was_head {
                    match pending_approvals.front().cloned() {
                        Some(next) => surface_dialog(store, conv, session_id, cur_mode, acc, &next),
                        None => set_mode(
                            store,
                            session_id,
                            SessionMode::Responding,
                            PendingWrite::Resolve(PendingOwner::Primary),
                            cur_mode,
                        ),
                    }
                }
                turn.is_answered(store, conv, session_id, cur_mode, acc, pending_approvals);
            }
            Some("set_model") => {
                let provider = value.get("provider").and_then(Value::as_str);
                let model_id = value.get("modelId").and_then(Value::as_str);
                if let (Some(provider), Some(model_id)) = (provider, model_id) {
                    let model = format!("{provider}/{model_id}");
                    apply_updates(
                        store,
                        conv,
                        session_id,
                        vec![AgentUpdate::Usage {
                            model: Some(model),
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
                }
            }
            _ => {}
        }
    }
    // An end that the chat has is no news.
    if turn.is_told(conv, session_id) {
        turn.give_up(store, conv, session_id, cur_mode, acc, pending_approvals);
    }
    for line in capture.lines() {
        let Ok(value) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        let id = value.get("id").cloned().unwrap_or(Value::Null).to_string();
        if !answered.contains(&id) {
            tracing::info!(session = %session_id, "pi: sending an answer the previous engine never sent");
            write_msg(stdin, &value).await?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle_message<W: AsyncWrite + Unpin + ?Sized>(
    value: &Value,
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    stdin: &mut W,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    yolo: &AtomicBool,
    pending_approvals: &mut std::collections::VecDeque<Value>,
    turn: &mut Turn,
) {
    let ty = value.get("type").and_then(Value::as_str).unwrap_or("");

    // Command acknowledgements (`{"type":"response", ...}`) carry no telemetry.
    if ty == "response" {
        turn.take(value);
        match refused(value).map(str::to_owned) {
            // The turn at work goes on.
            Some(why) if turn.is_on => {
                let beside = vec![AgentUpdate::SideError(why)];
                apply_updates(store, conv, session_id, beside, cur_mode, acc);
            }
            Some(why) => {
                let why = AgentUpdate::Error(why);
                let dialogs = &*pending_approvals;
                turn.fails(store, conv, session_id, why, false, cur_mode, acc, dialogs);
            }
            None => {}
        }
        return;
    }

    // Extension UI requests are server→client *requests* that must be answered
    // or the agent blocks. Dialog methods (confirm/select/input/editor) are the
    // approval seam; fire-and-forget methods (notify/setStatus/…) need no reply.
    if ty == "extension_ui_request" {
        let method = value.get("method").and_then(Value::as_str).unwrap_or("");
        let is_dialog = matches!(method, "confirm" | "select" | "input" | "editor");
        if !is_dialog {
            return; // notify / setStatus / setWidget / setTitle / set_editor_text
        }
        if yolo.load(Ordering::Relaxed) {
            // Auto-accept so the agent keeps working without surfacing a card.
            let _ = respond_ui(stdin, value, true).await;
        } else {
            // Remember the request so /approve can forward the user's decision
            // (see the decision branch above). Only the queue HEAD is
            // displayed: the store's pending is a single slot and the decision
            // branch answers the FIFO front, so surfacing a later arrival would
            // show the user one card and answer a different request.
            pending_approvals.push_back(value.clone());
            if pending_approvals.len() == 1 {
                surface_dialog(store, conv, session_id, cur_mode, acc, value);
            }
        }
        return;
    }

    turn.take(value);
    let mut updates = translate(value);
    if turn.fell.is_some() {
        // Pi may go on: the turn is not over before it gives up.
        updates.retain(|update| !matches!(update, AgentUpdate::Idle));
    }
    if ty == "agent_end" && turn.fell.is_none() {
        // A stop withdraws what was asked, and Pi does not say so. Left here,
        // it would keep the next request from being shown.
        pending_approvals.clear();
    }
    if !updates.is_empty() {
        apply_updates(store, conv, session_id, updates, cur_mode, acc);
    }
    if ty == "agent_settled" {
        match turn.given_up() {
            Some(_) if value["aborted"] == true => {
                let end = vec![AgentUpdate::Idle];
                apply_updates(store, conv, session_id, end, cur_mode, acc);
            }
            Some(why) => {
                let dialogs = &*pending_approvals;
                turn.fails(store, conv, session_id, why, false, cur_mode, acc, dialogs);
            }
            None => {}
        }
    }
}

/// Surface a parked Extension UI dialog as the session's pending Approval card.
///
/// The store holds a single pending slot, so only the *front* of
/// `pending_approvals` is ever displayed — later requests wait parked and are
/// re-surfaced here when the front is answered, keeping the displayed card and
/// the FIFO reply in sync (the same discipline `claude_stream::surface_approval`
/// and `codex::surface_approval` keep).
fn surface_dialog(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    req: &Value,
) {
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    // Clients name the card they answer by it.
    let mut raw = req.clone();
    if let Some(raw) = raw.as_object_mut() {
        raw.insert("pending_id".into(), dialog_id(req).into());
    }
    let updates = vec![AgentUpdate::PermissionPending {
        id: None,
        tool: Some(asked_tool(req).unwrap_or(method).to_string()),
        summary: dialog_summary(req),
        raw,
    }];
    apply_updates(store, conv, session_id, updates, cur_mode, acc);
}

/// The tool our own extension asks about ([`EXTENSION_TEMPLATE`]).
fn asked_tool(req: &Value) -> Option<&str> {
    let title = req["title"].as_str()?;
    let tool = title.strip_prefix("Allow ")?.strip_suffix('?')?;
    (req["method"] == "confirm" && !tool.contains(' ')).then_some(tool)
}

/// The id of a dialog, as its card's.
fn dialog_id(req: &Value) -> String {
    match &req["id"] {
        Value::String(id) => id.clone(),
        id => id.to_string(),
    }
}

/// Retire the FIFO head of the parked dialogs and hand it back so the caller
/// can answer it, then put the *next* parked dialog on the card — or, only when
/// the queue really is empty, declare the block over. `card`: the one that was
/// answered, as far as the client said; nothing is for another than the head.
///
/// The re-surface is the load-bearing half. Without it, answering one of two
/// concurrent dialogs cleared the card while pi stayed blocked on the second:
/// the session read `responding` with `pending: null` and nothing outside the
/// driver held the parked request, so it could only be killed. That is the
/// unresolvable-approval shape (`docs/unresolvable-approval-findings.md`),
/// reached through pi rather than through claude. `codex::resolve_approval` and
/// `claude_stream`'s decision arm keep the same discipline.
fn resolve_dialog(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    pending_approvals: &mut std::collections::VecDeque<Value>,
    card: Option<&str>,
) -> Option<Value> {
    let is_head = |card| pending_approvals.front().map(dialog_id).as_deref() == Some(card);
    if !card.is_none_or(is_head) {
        return None;
    }
    let head = pending_approvals.pop_front()?;
    match pending_approvals.front().cloned() {
        Some(next) => surface_dialog(store, conv, session_id, cur_mode, acc, &next),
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

/// Answer an Extension UI dialog request. `confirm` takes a boolean; `select`
/// resolves to an "allow"-ish option (or cancels on reject); `input`/`editor`
/// can't be synthesized meaningfully, so accept yields empty text and reject
/// cancels.
async fn respond_ui<W: AsyncWrite + Unpin + ?Sized>(
    stdin: &mut W,
    req: &Value,
    approve: bool,
) -> anyhow::Result<()> {
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let method = req
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("confirm");
    let mut msg = json!({ "type": "extension_ui_response", "id": id });
    match method {
        "confirm" => {
            msg["confirmed"] = json!(approve);
        }
        "select" if approve => {
            // Prefer an option whose label reads like an allow; fall back to the
            // first option offered.
            let opts = req.get("options").and_then(Value::as_array);
            let value = opts
                .and_then(|o| {
                    o.iter().filter_map(Value::as_str).find(|s| {
                        let l = s.to_ascii_lowercase();
                        l.contains("allow") || l.contains("yes") || l.contains("accept")
                    })
                })
                .or_else(|| opts.and_then(|o| o.first()).and_then(Value::as_str))
                .unwrap_or("Allow");
            msg["value"] = json!(value);
        }
        "input" | "editor" if approve => {
            msg["value"] = json!("");
        }
        _ => {
            msg["cancelled"] = json!(true);
        }
    }
    write_msg(stdin, &msg).await
}

/// Write one RPC message as a single LF-delimited JSON line.
async fn write_msg<W: AsyncWrite + Unpin + ?Sized>(
    stdin: &mut W,
    value: &Value,
) -> anyhow::Result<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    stdin.write_all(&line).await?;
    stdin.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::state::Pending;
    use crate::session::MessageOutcome;

    // idx 17 — session-file tailer: a mid-write partial line must not be
    // duplicated. When the tailer first catches a JSONL entry WITHOUT its
    // trailing newline (writer paused mid-append), the partial must be retained
    // and completed on a later poll — not re-read from its own start and
    // concatenated onto itself (which corrupts the JSON and drops the entry).
    #[tokio::test]
    async fn tail_reassembles_midwrite_partial_line() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let sid = "pi-tail-midwrite-test";
        store.register_managed(sid, "/tmp", "pi");

        let full_line = concat!(
            r#"{"type":"message","message":{"role":"assistant","#,
            r#""stopReason":"stop","content":[{"type":"text","text":"Hello world"}],"#,
            r#""usage":{"input":10,"output":5}}}"#,
            "\n"
        );
        // Split before the trailing newline so the first read sees a partial line.
        let cut = full_line.len() / 2;
        let (partial, _completion) = full_line.split_at(cut);
        assert!(!partial.ends_with('\n'));

        let path = std::env::temp_dir().join(format!(
            "pi_tail_midwrite_{}_{}.jsonl",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&path, partial).unwrap();

        let handle = {
            let store = store.clone();
            let conv = conv.clone();
            let sid = sid.to_string();
            let path = path.clone();
            tokio::spawn(async move {
                let (_going, over) = tokio::sync::watch::channel(false);
                let _ = tail_session_file(
                    &store,
                    &conv,
                    &sid,
                    &path,
                    None,
                    false,
                    &tokio::sync::watch::channel(None).1,
                    &Mutex::default(),
                    None,
                    over,
                )
                .await;
            })
        };

        // First poll (t≈0) reads the partial; tailer then sleeps ~300ms.
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        // Now complete the line; later polls must reassemble it correctly.
        std::fs::write(&path, full_line).unwrap();
        // Give several 300ms poll cycles to observe the completion.
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        handle.abort();

        let items = conv.snapshot(sid).map(|(_, i)| i).unwrap_or_default();
        let _ = std::fs::remove_file(&path);

        assert!(
            items.iter().any(|it| matches!(
                it,
                ConversationItem::AssistantText { text, .. } if text == "Hello world"
            )),
            "assistant entry lost — mid-write partial was duplicated and failed to parse; items = {items:?}"
        );
    }

    /// A Pi in its terminal that says `works` of itself, its file, and what
    /// its row tells of the turn.
    struct Terminal {
        file: std::path::PathBuf,
        store: SessionStore,
        works: tokio::sync::watch::Sender<Option<bool>>,
        // Dropped last.
        dir: tempfile::TempDir,
    }

    impl Terminal {
        fn writes(&self, entries: &[Value]) {
            use std::io::Write;
            let mut file = std::fs::File::options()
                .create(true)
                .append(true)
                .open(&self.file);
            let text: String = entries.iter().map(|entry| format!("{entry}\n")).collect();
            file.as_mut().unwrap().write_all(text.as_bytes()).unwrap();
        }

        fn fell_short(&self) -> Option<bool> {
            let turn = self.store.get("s").unwrap().last_turn;
            turn.map(|turn| turn.outcome.fell_short())
        }

        /// Read the file, launched at 0 by this engine or not, while `look` runs.
        async fn read<T>(
            works: Option<bool>,
            is_new: bool,
            before: &[Value],
            look: impl AsyncFnOnce(&Terminal) -> T,
        ) -> T {
            let dir = tempfile::tempdir().unwrap();
            let pi = Terminal {
                file: dir.path().join("session.jsonl"),
                store: SessionStore::new(),
                works: tokio::sync::watch::channel(works).0,
                dir,
            };
            pi.writes(before);
            pi.store.register_managed("s", "/tmp", "pi");
            let (conv, sent, at_work) = (
                ConversationStore::new(),
                Mutex::default(),
                pi.works.subscribe(),
            );
            let (going, over) = tokio::sync::watch::channel(false);
            let path = pi.dir.path().join("session.jsonl");
            let tail = tail_session_file(
                &pi.store,
                &conv,
                "s",
                &path,
                Some(1),
                is_new,
                &at_work,
                &sent,
                None,
                over,
            );
            let look = async {
                let seen = look(&pi).await;
                going.send(true).unwrap();
                seen
            };
            let (tailed, seen) = tokio::join!(tail, look);
            tailed.unwrap();
            seen
        }
    }

    fn message(role: &str, stop: &str) -> Value {
        json!({ "type": "message", "message": { "role": role, "stopReason": stop,
            "content": [{ "type": "text", "text": "words" }] } })
    }

    /// Messages an earlier engine put into the chat, which did not get to see
    /// all that Pi had written before them.
    #[tokio::test(start_paused = true)]
    async fn a_message_sent_after_an_answer_stays_after_it_through_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let line = |at: i64, role: &str, text: &str| {
            json!({ "type": "message", "timestamp": rfc3339_of_ms(at), "message": {
                "role": role, "stopReason": "stop",
                "content": [{ "type": "text", "text": text }] } })
        };
        let lines = [
            line(1_000, "user", "one"),
            line(2_000, "assistant", "first answer"),
            line(3_000, "user", "two"),
            line(4_000, "assistant", "second answer"),
            line(6_000, "user", "three"),
            line(7_000, "assistant", "third answer"),
        ];
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(&path, text).unwrap();
        let sent = json!([
            {"id": "m2", "text": "two", "at": 2_900, "typed": true},
            {"id": "m3", "text": "three", "at": 5_000, "typed": true},
        ]);
        let left: Vec<Typed> = serde_json::from_value(sent).unwrap();
        let (store, conv) = (SessionStore::new(), ConversationStore::new());
        store.register_managed("s", "/tmp", "pi");
        show_sent(&conv, "s", &left);
        let (_, over) = tokio::sync::watch::channel(true);
        let unsaid = tokio::sync::watch::channel(None).1;
        let sent = Mutex::new(Sent::of(left));
        let tail = tail_session_file(
            &store,
            &conv,
            "s",
            &path,
            Some(1),
            false,
            &unsaid,
            &sent,
            None,
            over,
        );
        tail.await.unwrap();
        let (_, items) = conv.snapshot("s").unwrap();
        let said = items.iter().map(|item| json!(item)["text"].clone());
        assert_eq!(
            said.collect::<Vec<_>>(),
            [
                "one",
                "first answer",
                "two",
                "second answer",
                "three",
                "third answer"
            ]
        );
    }

    /// What Pi 1.12 writes after a stop at the limit, and before it tries again.
    fn taken_back() -> Value {
        json!({ "type": "context_edit", "targetId": "x", "replacement": null })
    }

    async fn wait(secs: u64) {
        tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_turn_in_a_terminal_ends_as_failed_once_pi_rests_after_a_bad_end() {
        let bad = || message("assistant", "length");
        for (then, fails) in [
            (vec![bad()], true),
            (vec![bad(), json!({ "type": "compaction" })], true),
            (vec![bad(), taken_back()], true),
            (vec![message("assistant", "error"), taken_back()], true),
            (vec![bad(), message("assistant", "stop")], false),
        ] {
            let before = [message("user", "")];
            Terminal::read(Some(true), false, &before, async |pi| {
                wait(1).await;
                pi.writes(&then);
                wait(100).await;
                let so_far = pi.fell_short();
                assert_eq!(so_far, (!fails).then_some(false), "Pi is at work: {then:?}");
                pi.works.send_replace(Some(false));
                wait(1).await;
                assert_eq!(pi.fell_short(), Some(fails), "{then:?}");
            })
            .await;
            // One that does not tell.
            Terminal::read(None, false, &before, async |pi| {
                wait(1).await;
                pi.writes(&then);
                wait(20).await;
                assert_eq!(pi.fell_short(), (!fails).then_some(false), "{then:?}");
                wait(20).await;
                assert_eq!(pi.fell_short(), Some(fails), "{then:?}");
            })
            .await;
        }
    }

    /// Pi makes its file with the first answer, so that is there when it is
    /// first read.
    #[tokio::test(start_paused = true)]
    async fn a_first_turn_that_fails_at_once_is_told() {
        let header = json!({ "type": "session", "timestamp": "2026-12-31T07:29:01.000Z" });
        let refused = [header, message("user", ""), message("assistant", "error")];
        for (is_new, told) in [(true, true), (false, false)] {
            Terminal::read(Some(false), is_new, &refused, async |pi| {
                wait(2).await;
                assert_eq!(pi.fell_short(), Some(told));
            })
            .await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_terminal_says_whether_pi_is_at_work() {
        let (output, _keep) = broadcast::channel(8);
        let (said, at_work) = tokio::sync::watch::channel(None);
        let follow = tokio::spawn(follow_status(Some(output.subscribe()), said));
        for (bytes, is) in [
            (&b"words \x1b]0;pi\x07"[..], None),
            (b"\x1b]7501;state=working:app=pi\x1b\\more", Some(true)),
            // In the middle of it, and of its name.
            (b"\x1b]75", Some(true)),
            (b"01;state=do", Some(true)),
            (b"ne:app=pi\x1b\\", Some(false)),
            (
                b"\x1b]7501;state=blocked:app=pi:kind=question\x1b\\",
                Some(true),
            ),
            (
                b"\x1b]7501;state=working\x1b\\x\x1b]7501;state=error:msg=eA==\x1b\\",
                Some(false),
            ),
        ] {
            output.send(bytes.to_vec()).unwrap();
            wait(1).await;
            assert_eq!(*at_work.borrow(), is, "{bytes:?}");
        }
        follow.abort();
    }

    /// The writer's page ends inside a character.
    #[tokio::test(start_paused = true)]
    async fn a_line_cut_inside_a_character_is_read_once_it_is_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let said = |text: &str| {
            let message = serde_json::json!({ "type": "message", "message": {
                "role": "assistant", "stopReason": "stop",
                "content": [{ "type": "text", "text": text }],
            } });
            format!("{message}\n").into_bytes()
        };
        let mut whole = said("in \u{65e5}\u{672c}. ");
        let cut = whole.iter().position(|byte| !byte.is_ascii()).unwrap() + 1;
        whole.extend(said("And on."));
        std::fs::write(&path, &whole[..cut]).unwrap();
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        store.register_managed("pi-cut", "/tmp", "pi");
        let (going, over) = tokio::sync::watch::channel(false);
        let sent = Mutex::default();
        let unsaid = tokio::sync::watch::channel(None).1;
        let tail = tail_session_file(
            &store, &conv, "pi-cut", &path, None, false, &unsaid, &sent, None, over,
        );
        let write = async {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            std::fs::write(&path, &whole).unwrap();
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            going.send(true).unwrap();
        };
        let (tailed, ()) = tokio::join!(tail, write);
        tailed.unwrap();
        let chat = serde_json::to_string(&conv.snapshot("pi-cut").unwrap().1).unwrap();
        assert!(chat.contains("in \u{65e5}\u{672c}. And on."), "{chat}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_tui_is_ready_at_its_title_and_not_before() {
        let (output, _keep) = broadcast::channel(8);
        let ready = started(output.subscribe());
        tokio::pin!(ready);
        let wait = std::time::Duration::from_secs(1);
        for early in [&b"\x1b[?2004h an editor"[..], b"\x1b]11;?\x07\x1b", b"]"] {
            output.send(early.to_vec()).unwrap();
            assert!(tokio::time::timeout(wait, &mut ready).await.is_err());
        }
        output.send(b"0;pi - project\x07".to_vec()).unwrap();
        tokio::time::timeout(wait, ready).await.unwrap();
    }

    /// Pi makes the file with the first message, however late that comes.
    #[tokio::test(start_paused = true)]
    async fn a_session_file_is_waited_for_as_long_as_it_takes() {
        let store = SessionStore::new();
        store.register_managed("pi-late", "/tmp", "pi");
        let find = discover_session_file(&store, "pi-late", "/nowhere/at/all");
        tokio::pin!(find);
        let hour = std::time::Duration::from_secs(3600);
        assert!(tokio::time::timeout(hour, &mut find).await.is_err());
    }

    fn save_chats(conv: &ConversationStore, dir: &std::path::Path) {
        let state = crate::store::Db::open(dir.join("state.db")).unwrap();
        conv.save_chats_in(&dir.join("chats.db"), &state);
    }

    /// A saved chat of `pi-file` in `dir`, as an engine that starts opens it,
    /// having read the session file `lines` once.
    async fn read_file(dir: &std::path::Path, lines: &[Value], launched_at: i64) -> Vec<Value> {
        let sid = "pi-file";
        let path = dir.join("session.jsonl");
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(&path, text).unwrap();
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        save_chats(&conv, dir);
        store.register_managed(sid, "/tmp", "pi");
        conv.open_chat(sid, "pi", None, conv.load_chat(sid));
        // The TUI is gone: one look at all of it.
        let (_, over) = tokio::sync::watch::channel(true);
        tail_session_file(
            &store,
            &conv,
            sid,
            &path,
            Some(launched_at),
            false,
            &tokio::sync::watch::channel(None).1,
            &Mutex::default(),
            None,
            over,
        )
        .await
        .unwrap();
        conv.close_chats(false, std::time::Duration::from_secs(20));
        let items = conv.snapshot(sid).map_or(Vec::new(), |(_, items)| items);
        items
            .iter()
            .map(|item| {
                let mut item = serde_json::to_value(item).unwrap();
                item.as_object_mut().unwrap().remove("message_id");
                item
            })
            .collect()
    }

    /// Two turns as pi 1.12 writes them, and a line of nothing.
    fn session_file() -> Vec<Value> {
        let entry = |second: u32, message: Value| json!({ "type": "message", "id": format!("e{second}"), "timestamp": format!("2026-12-31T07:29:{second:02}.500Z"), "message": message });
        vec![
            json!({ "type": "session", "version": 3, "id": "pi-file", "timestamp": "2026-12-31T07:29:01.000Z", "cwd": "/tmp" }),
            entry(
                2,
                json!({ "role": "user", "content": [{ "type": "text", "text": "look" }] }),
            ),
            entry(
                3,
                json!({ "role": "assistant", "stopReason": "toolUse", "content": [
                    { "type": "thinking", "thinking": "hm" },
                    { "type": "text", "text": "Looking." },
                    { "type": "toolCall", "id": "c1", "name": "bash", "arguments": { "command": "ls" } },
                ] }),
            ),
            entry(
                4,
                json!({ "role": "toolResult", "toolCallId": "c1", "toolName": "bash", "isError": false,
                    "content": [{ "type": "text", "text": "a.txt" }] }),
            ),
            Value::Null,
            entry(
                5,
                json!({ "role": "assistant", "stopReason": "stop", "content": [{ "type": "text", "text": "One file." }] }),
            ),
            entry(6, json!({ "role": "user", "content": "again" })),
            entry(
                7,
                json!({ "role": "assistant", "stopReason": "stop", "content": [{ "type": "text", "text": "Still one." }] }),
            ),
        ]
    }

    #[tokio::test]
    async fn a_session_file_read_again_adds_only_what_the_chat_lacks() {
        let lines = session_file();
        let dir = tempfile::tempdir().unwrap();
        let whole = read_file(dir.path(), &lines, 0).await;
        let kinds: Vec<&str> = whole.iter().map(|i| i["kind"].as_str().unwrap()).collect();
        assert_eq!(
            kinds,
            [
                "user_message",
                "assistant_text",
                "tool_use",
                "tool_result",
                "assistant_text",
                "user_message",
                "assistant_text"
            ]
        );
        assert_eq!(whole[3]["timestamp"], "2026-12-31T07:29:04.500Z");
        for read in 0..=lines.len() {
            let dir = tempfile::tempdir().unwrap();
            read_file(dir.path(), &lines[..read], 0).await;
            assert_eq!(
                read_file(dir.path(), &lines, 0).await,
                whole,
                "after {read}"
            );
            assert_eq!(
                read_file(dir.path(), &lines, 0).await,
                whole,
                "after {read}"
            );
        }
    }

    fn said_at(line: &Value, text: &str) -> ConversationItem {
        ConversationItem::UserMessage {
            text: text.into(),
            uuid: None,
            receipt_uuid: None,
            message_id: None,
            timestamp: line["timestamp"].as_str().map(str::to_owned),
        }
    }

    #[tokio::test]
    async fn a_chat_of_a_headless_pi_goes_on_in_a_terminal_without_doubling() {
        let lines = session_file();
        let dir = tempfile::tempdir().unwrap();
        let headless = ConversationStore::new();
        save_chats(&headless, dir.path());
        headless.open_chat("pi-file", "pi", None, None);
        let conv = headless.from_source("pi-file", "a process");
        conv.push("pi-file", vec![said_at(&lines[1], "look")]);
        headless.close_chats(false, std::time::Duration::from_secs(20));

        // The terminal is started after the first turn, and once more.
        let launched = row_timestamp_ms(&lines[6]).unwrap();
        for _ in 0..2 {
            let chat = read_file(dir.path(), &lines, launched).await;
            let texts: Vec<&str> = chat.iter().map(|i| i["text"].as_str().unwrap()).collect();
            assert_eq!(texts, ["look", "again", "Still one."]);
        }
    }

    #[tokio::test]
    async fn a_chat_whose_conversation_pi_no_longer_has_says_so_once() {
        let dir = tempfile::tempdir().unwrap();
        let before = ConversationStore::new();
        save_chats(&before, dir.path());
        before.open_chat("pi-file", "pi", None, None);
        let earlier = json!({ "timestamp": "2026-12-31T07:28:00.000Z" });
        before.push("pi-file", vec![said_at(&earlier, "earlier")]);
        before.close_chats(false, std::time::Duration::from_secs(20));

        let lines = session_file();
        let launched = row_timestamp_ms(&lines[0]).unwrap();
        for _ in 0..2 {
            let chat = read_file(dir.path(), &lines[..2], launched).await;
            let texts: Vec<&str> = chat.iter().map(|i| i["text"].as_str().unwrap()).collect();
            assert_eq!(texts.len(), 3, "{texts:?}");
            assert_eq!((texts[0], texts[2]), ("earlier", "look"));
            assert!(texts[1].contains("does not remember"));
        }
    }

    #[test]
    fn a_finished_tool_brings_its_output() {
        let event = json!({
            "type": "tool_execution_end", "toolCallId": "c1", "toolName": "bash",
            "result": { "content": [{ "type": "text", "text": "a.txt" }], "details": {} },
            "isError": true,
        });
        assert_eq!(
            translate(&event),
            vec![AgentUpdate::ToolResult {
                tool_use_id: "c1".into(),
                content: "a.txt".into(),
                is_error: true,
            }]
        );
    }

    #[test]
    fn agent_start_is_busy() {
        assert_eq!(
            translate(&json!({ "type": "agent_start" })),
            vec![AgentUpdate::Busy]
        );
        assert_eq!(
            translate(&json!({ "type": "turn_start" })),
            vec![AgentUpdate::Busy]
        );
    }

    #[test]
    fn agent_end_is_idle() {
        assert_eq!(
            translate(&json!({ "type": "agent_end" })),
            vec![AgentUpdate::Idle]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_turn_fails_once_pi_has_given_up_on_it_and_not_before() {
        let said = |stop: &str| json!({ "type": "message_end", "message": { "role": "assistant", "stopReason": stop, "errorMessage": "overloaded" } });
        let end = |retries: bool| json!({ "type": "agent_end", "willRetry": retries });
        let start = json!({ "type": "agent_start" });
        let settled = |aborted: bool| json!({ "type": "agent_settled", "aborted": aborted });
        let words = json!({ "type": "message_update", "assistantMessageEvent": { "type": "text_delta", "delta": "done" } });
        let cases = [
            // It tries again, and succeeds.
            (
                vec![
                    said("error"),
                    end(true),
                    start.clone(),
                    words.clone(),
                    said("stop"),
                    end(false),
                    settled(false),
                ],
                None,
            ),
            // It compacts, and goes on.
            (
                vec![
                    words.clone(),
                    said("length"),
                    end(false),
                    start,
                    words,
                    said("stop"),
                    end(false),
                    settled(false),
                ],
                None,
            ),
            (
                vec![said("error"), end(false), settled(false)],
                Some("overloaded"),
            ),
            (
                vec![said("length"), end(false), settled(false)],
                Some("token limit"),
            ),
            (vec![said("error"), end(true), settled(true)], None),
        ];
        for (events, why) in cases {
            let (_child, mut stdin) = dev_null_stdin().await;
            let (store, conv) = (SessionStore::new(), ConversationStore::new());
            store.register_managed("s", "/tmp", "pi");
            let (mut mode, mut acc) = (SessionMode::Input, UsageAcc::new());
            let (mut pending, mut turn) = (Default::default(), Turn::default());
            note_user_send(&store, "s", &mut mode);
            for event in &events {
                handle_message(
                    event,
                    &store,
                    &conv,
                    "s",
                    &mut stdin,
                    &mut mode,
                    &mut acc,
                    &AtomicBool::new(false),
                    &mut pending,
                    &mut turn,
                )
                .await;
                if event["willRetry"] == true {
                    assert_eq!(mode, SessionMode::Responding, "it is still at it");
                }
            }
            let failed = store
                .get("s")
                .unwrap()
                .last_turn
                .and_then(|turn| turn.reason);
            match why {
                Some(why) => assert!(failed.unwrap().contains(why)),
                None => assert_eq!(failed, None, "{events:?}"),
            }
        }
    }

    /// A headless Pi that answers each of `prompts`, sent once the chat has the
    /// words before it, with the next of `turns`, and
    /// what its session came to once `until` holds.
    #[cfg(unix)]
    async fn headless(
        turns: &[&[Value]],
        prompts: &[(&str, &str)],
        until: impl Fn(&SessionStore, &str) -> bool,
    ) -> (SessionStore, String) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mut script = String::from("#!/bin/sh\n");
        for (ix, events) in turns.iter().enumerate() {
            let lines: String = events.iter().map(|event| format!("{event}\n")).collect();
            std::fs::write(dir.path().join(ix.to_string()), lines).unwrap();
            script.push_str(&format!(
                "read -r line; cat {}/{ix}\n",
                dir.path().display()
            ));
        }
        script.push_str("cat >/dev/null\n");
        let bin = dir.path().join("pi");
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (store, conv) = (SessionStore::new(), ConversationStore::new());
        store.register_managed("s", "/tmp", "pi");
        let cfg = RpcConfig {
            session_id: "s".into(),
            cwd: dir.path().to_string_lossy().into(),
            bin: bin.to_string_lossy().into(),
            ..serde_json::from_value(json!({
                "session_id": "s", "cwd": "", "bin": "", "yolo": false, "facade": {}
            }))
            .unwrap()
        };
        let chat = || {
            let items = conv.snapshot("s").unwrap_or_default().1;
            items
                .iter()
                .map(|item| json!(item)["text"].to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let watch = async {
            for (after, prompt) in prompts {
                while !chat().contains(after) {
                    wait_ms(10).await;
                }
                while store.submit_message("s", prompt.to_string()) != MessageOutcome::Sent {
                    wait_ms(10).await;
                }
            }
            let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while !until(&store, &chat()) && std::time::Instant::now() < end {
                wait_ms(20).await;
            }
        };
        tokio::select! {
            ran = run_session(&store, &conv, &cfg) => panic!("it ended: {ran:?}"),
            () = watch => {}
        }
        let chat = chat();
        (store, chat)
    }

    #[cfg(unix)]
    async fn wait_ms(ms: u64) {
        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    }

    #[cfg(unix)]
    fn failed(store: &SessionStore) -> Option<String> {
        store.get("s")?.last_turn?.reason
    }

    #[cfg(unix)]
    fn refusal() -> Value {
        json!({ "type": "response", "command": "prompt", "success": false, "error": "No API key found" })
    }

    /// As Pi 0.80.3 and 1.12 answer without an API key: with nothing else.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_prompt_that_pi_refuses_is_a_failed_turn() {
        let (store, chat) = headless(&[&[refusal()]], &[("", "hi")], |store, _| {
            failed(store).is_some()
        })
        .await;
        assert!(failed(&store).unwrap().contains("No API key found"));
        assert_eq!(store.get("s").unwrap().mode, SessionMode::Input);
        assert_eq!(chat.matches("Error: No API key found").count(), 1, "{chat}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_prompt_refused_beside_a_turn_leaves_that_at_work() {
        let start = json!({ "type": "agent_start" });
        let (store, chat) = headless(
            &[&[start], &[refusal()]],
            &[("", "one"), ("", "two")],
            |_, chat| chat.contains("No API key"),
        )
        .await;
        assert!(chat.contains("No API key"), "{chat}");
        assert_eq!(store.get("s").unwrap().mode, SessionMode::Responding);
        assert_eq!(failed(&store), None);
    }

    /// What Pi 0.80.3 says when the key is wrong.
    #[cfg(unix)]
    fn wrong_key() -> [Value; 3] {
        [
            json!({ "type": "agent_start" }),
            json!({ "type": "message_end", "message": { "role": "assistant", "stopReason": "error", "errorMessage": "401 bad key" } }),
            json!({ "type": "agent_end", "willRetry": false }),
        ]
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_pi_that_does_not_say_it_settled_fails_its_turn_all_the_same() {
        let (store, chat) = headless(&[&wrong_key()], &[("", "hi")], |store, _| {
            failed(store).is_some()
        })
        .await;
        assert!(failed(&store).unwrap().contains("401 bad key"));
        assert_eq!(chat.matches("Error: 401 bad key").count(), 1, "{chat}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_message_sent_right_after_a_failure_comes_below_it() {
        let mut turn = wrong_key().to_vec();
        turn.push(json!({ "type": "extension_error", "error": "all is read" }));
        let prompts = [("", "one"), ("all is read", "two")];
        let (_, chat) = headless(&[&turn, &[]], &prompts, |_, chat| chat.contains("two")).await;
        let at = |words: &str| {
            chat.find(words)
                .unwrap_or_else(|| panic!("{words}: {chat}"))
        };
        assert!(at("one") < at("401 bad key") && at("401 bad key") < at("two"));
    }

    /// The events of Pi 0.80.3, which has no `agent_settled`.
    #[tokio::test(start_paused = true)]
    async fn a_turn_that_may_go_on_is_not_given_up() {
        let fell = json!({ "type": "message_end", "message": { "role": "assistant", "stopReason": "error", "errorMessage": "503" } });
        let bare = |ty: &str| json!({ "type": ty });
        let end = |retries: bool| json!({ "type": "agent_end", "willRetry": retries });
        let compacted = |retries: bool| json!({ "type": "compaction_end", "willRetry": retries });
        let gives_up =
            |why: &str| json!({ "type": "auto_retry_end", "success": false, "finalError": why });
        for (events, fails) in [
            (vec![end(false)], true),
            (vec![end(true)], false),
            (vec![end(true), bare("auto_retry_start")], false),
            (vec![end(false), bare("compaction_start")], false),
            (
                vec![end(false), bare("compaction_start"), compacted(true)],
                false,
            ),
            (
                vec![end(false), bare("compaction_start"), compacted(false)],
                true,
            ),
            (vec![end(false), gives_up("503")], true),
            (vec![end(true), gives_up("Retry cancelled")], false),
            (vec![end(false), bare("agent_start")], false),
        ] {
            let mut turn = Turn::default();
            turn.take(&bare("agent_start"));
            turn.take(&fell);
            events.iter().for_each(|event| turn.take(event));
            let over = tokio::time::timeout(
                std::time::Duration::from_secs(60),
                until(turn.waits_until()),
            );
            assert_eq!(over.await.is_ok(), fails, "{events:?}");
            assert_eq!(turn.given_up().is_some(), fails, "{events:?}");
        }
    }

    #[test]
    fn a_compaction_in_the_middle_of_a_turn_leaves_it_on() {
        let mut turn = Turn::default();
        for ty in ["agent_start", "compaction_start", "compaction_end"] {
            turn.take(&json!({ "type": ty }));
        }
        assert!(turn.is_on);
        turn.take(&json!({ "type": "agent_end" }));
        assert!(!turn.is_on);
    }

    /// An engine that reads the journal again finds the end in the chat.
    #[tokio::test]
    async fn a_failure_the_chat_has_is_not_told_again() {
        let (store, conv) = (SessionStore::new(), ConversationStore::new());
        store.register_managed("s", "/tmp", "pi");
        for stop in ["error", "length"] {
            conv.push("s", vec![user_message("hi")]);
            let before = conv.snapshot("s").unwrap().1.len();
            for _ in 0..2 {
                let (mut mode, mut acc) = (SessionMode::Input, UsageAcc::new());
                store.note_turn_fault("s", None);
                note_user_send(&store, "s", &mut mode);
                let mut turn = Turn::default();
                turn.take(&json!({ "type": "message_end", "message": { "role": "assistant", "stopReason": stop, "errorMessage": "503" } }));
                turn.take(&json!({ "type": "agent_end" }));
                let dialogs = Default::default();
                turn.give_up(&store, &conv, "s", &mut mode, &mut acc, &dialogs);
                assert!(store.get("s").unwrap().last_turn.unwrap().reason.is_some());
                assert_eq!(conv.snapshot("s").unwrap().1.len(), before + 1, "{stop}");
            }
        }
    }

    /// A Pi that says when it settled may have hooks that take their time.
    #[test]
    fn a_pi_that_settles_is_waited_for() {
        let bad = json!({ "type": "message_end", "message": { "role": "assistant", "stopReason": "error" } });
        let end = json!({ "type": "agent_end", "willRetry": false });
        for says in [
            json!({ "type": "response", "command": "prompt", "success": true, "data": { "disposition": "started" } }),
            json!({ "type": "agent_settled" }),
        ] {
            let mut turn = Turn::default();
            [&says, &bad, &end]
                .iter()
                .for_each(|event| turn.take(event));
            assert!(turn.waits_until().is_none());
            assert!(turn.given_up().is_some());
        }
    }

    /// Pi still waits for the answer to it.
    #[tokio::test]
    async fn a_refused_message_leaves_a_dialog_on_screen() {
        let (store, conv) = (SessionStore::new(), ConversationStore::new());
        store.register_managed("s", "/tmp", "pi");
        let (mut mode, mut acc) = (SessionMode::Input, UsageAcc::new());
        let (mut pending, mut turn) = (Default::default(), Turn::default());
        let no = json!({ "type": "response", "command": "prompt", "success": false, "error": "No API key found" });
        for event in [dialog(1, "first"), no] {
            handle_message(
                &event,
                &store,
                &conv,
                "s",
                &mut tokio::io::sink(),
                &mut mode,
                &mut acc,
                &AtomicBool::new(false),
                &mut pending,
                &mut turn,
            )
            .await;
        }
        let state = store.get("s").unwrap();
        assert_eq!(state.mode, SessionMode::Approval);
        assert!(state.pending().is_some());
        let chat = json!(conv.snapshot("s").unwrap().1).to_string();
        assert!(chat.contains("No API key found"), "{chat}");
        // Its answer ends the turn, as the failure it was.
        resolve_dialog(&store, &conv, "s", &mut mode, &mut acc, &mut pending, None).unwrap();
        turn.is_answered(&store, &conv, "s", &mut mode, &mut acc, &pending);
        let state = store.get("s").unwrap();
        assert_eq!(state.mode, SessionMode::Input);
        assert!(state
            .last_turn
            .unwrap()
            .reason
            .unwrap()
            .contains("No API key found"));
    }

    /// Pi drops a dialog by its own timeout and says nothing.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dialog_of_an_earlier_turn_does_not_hide_a_failure() {
        let mut first = vec![dialog(1, "first")];
        first.push(json!({ "type": "agent_end", "willRetry": false }));
        first.push(json!({ "type": "extension_error", "error": "all is read" }));
        let prompts = [("", "one"), ("all is read", "two")];
        let (store, chat) = headless(&[&first, &wrong_key()], &prompts, |store, chat| {
            chat.contains("401 bad key") && failed(store).is_some()
        })
        .await;
        assert!(failed(&store).unwrap().contains("401 bad key"), "{chat}");
        assert_eq!(store.get("s").unwrap().mode, SessionMode::Input);
    }

    /// What an engine that starts has after it read the journal `lines`.
    async fn read_journal(
        dir: &std::path::Path,
        lines: &[(Stream, Value)],
        is_first: bool,
    ) -> (ConversationStore, SessionMode, Option<String>, bool) {
        let (store, conv) = (SessionStore::new(), ConversationStore::new());
        save_chats(&conv, dir);
        store.register_managed("s", "/tmp", "pi");
        conv.open_chat("s", "pi", None, conv.load_chat("s"));
        let chat = conv.from_source("s", "life");
        let (mut mode, mut acc) = (SessionMode::Input, UsageAcc::new());
        let (mut pending, mut turn) = (Default::default(), Turn::default());
        let (mut role, mut unread) = (Some("Role.".to_owned()), 0);
        let record = |(stream, line): &(Stream, Value)| Record {
            stream: *stream,
            data: format!("{line}\n").into_bytes(),
        };
        replay_journal(
            lines.iter().map(record).collect(),
            &store,
            &chat,
            "s",
            &mut tokio::io::sink(),
            &mut mode,
            &mut acc,
            &AtomicBool::new(false),
            &mut pending,
            &mut turn,
            &mut role,
            &mut unread,
        )
        .await
        .unwrap();
        assert_eq!(unread, 0);
        if is_first {
            turn.give_up(&store, &chat, "s", &mut mode, &mut acc, &pending);
        }
        conv.close_chats(false, std::time::Duration::from_secs(20));
        let failed = store
            .get("s")
            .unwrap()
            .last_turn
            .and_then(|turn| turn.reason);
        (conv, mode, failed, role.is_some())
    }

    #[tokio::test]
    async fn an_engine_that_starts_knows_a_failure_the_chat_has() {
        let failure = json!({ "type": "message_end", "message": { "role": "assistant", "stopReason": "error", "errorMessage": "503" } });
        let lines = [
            (Stream::Stdin, prompt("Role.\n\nhi")),
            (
                Stream::Stdout,
                json!({ "type": "message_start", "message": { "role": "user" } }),
            ),
            (Stream::Stdout, failure),
            (
                Stream::Stdout,
                json!({ "type": "agent_end", "willRetry": false }),
            ),
        ];
        let dir = tempfile::tempdir().unwrap();
        for is_first in [true, false] {
            let (conv, mode, failed, _) = read_journal(dir.path(), &lines, is_first).await;
            // At once, so the recorded end of the turn stands.
            assert_eq!(mode, SessionMode::Input);
            assert!(failed.unwrap().contains("503"));
            assert_eq!(conv.snapshot("s").unwrap().1.len(), 2, "first: {is_first}");
        }
    }

    #[tokio::test]
    async fn a_refused_message_takes_no_role_with_it() {
        let no = json!({ "type": "response", "command": "prompt", "success": false, "error": "No API key found" });
        let lines = [(Stream::Stdin, prompt("Role.\n\nhi")), (Stream::Stdout, no)];
        let dir = tempfile::tempdir().unwrap();
        let (conv, mode, failed, has_role) = read_journal(dir.path(), &lines, false).await;
        assert!(has_role, "the next message takes it");
        assert_eq!(mode, SessionMode::Input);
        assert!(failed.unwrap().contains("No API key found"));
        let chat = json!(conv.snapshot("s").unwrap().1).to_string();
        assert!(!chat.contains("Role."), "{chat}");
    }

    #[test]
    fn turn_end_does_not_idle_but_pulls_usage() {
        // turn_end is one round inside the loop — must not flip to Input.
        let ev =
            json!({ "type": "turn_end", "message": { "usage": { "input": 10, "output": 2 } } });
        assert_eq!(
            translate(&ev),
            vec![AgentUpdate::Usage {
                model: None,
                input_tokens: Some(10),
                output_tokens: Some(2),
                cached_input_tokens: None,
                cost_usd: None,
                context_tokens: Some(12),
                context_window: None,
            }]
        );
        // No message → no updates (and still not Idle).
        assert!(translate(&json!({ "type": "turn_end" })).is_empty());
    }

    #[test]
    fn message_update_text_delta_is_busy_plus_text() {
        let ev = json!({
            "type": "message_update",
            "assistantMessageEvent": { "type": "text_delta", "contentIndex": 0, "delta": "Hello " }
        });
        assert_eq!(
            translate(&ev),
            vec![
                AgentUpdate::Busy,
                AgentUpdate::AssistantText("Hello ".into())
            ]
        );
    }

    #[test]
    fn message_update_non_text_delta_is_just_busy() {
        let ev = json!({
            "type": "message_update",
            "assistantMessageEvent": { "type": "thinking_delta", "delta": "hmm" }
        });
        assert_eq!(translate(&ev), vec![AgentUpdate::Busy]);
    }

    #[test]
    fn tool_execution_start_is_tool_use() {
        let ev = json!({
            "type": "tool_execution_start",
            "toolCallId": "call_123",
            "toolName": "bash",
            "args": { "command": "ls -la" }
        });
        assert_eq!(
            translate(&ev),
            vec![AgentUpdate::ToolUse {
                id: "call_123".into(),
                name: "bash".into(),
                input: json!({ "command": "ls -la" }),
            }]
        );
    }

    #[test]
    fn message_end_extracts_usage_and_model() {
        let ev = json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "model": "claude-sonnet-4-20250514",
                "usage": { "input": 1200, "output": 340, "cost": 0.0123 }
            }
        });
        assert_eq!(
            translate(&ev),
            vec![AgentUpdate::Usage {
                model: Some("claude-sonnet-4-20250514".into()),
                input_tokens: Some(1200),
                output_tokens: Some(340),
                cached_input_tokens: None,
                cost_usd: Some(0.0123),
                context_tokens: Some(1540),
                context_window: None,
            }]
        );
    }

    #[test]
    fn usage_accepts_camelcase_token_keys() {
        let ev = json!({
            "type": "message_end",
            "message": { "usage": { "inputTokens": 5, "outputTokens": 7 } }
        });
        assert_eq!(
            translate(&ev),
            vec![AgentUpdate::Usage {
                model: None,
                input_tokens: Some(5),
                output_tokens: Some(7),
                cached_input_tokens: None,
                cost_usd: None,
                context_tokens: Some(12),
                context_window: None,
            }]
        );
    }

    #[test]
    fn extension_error_is_beside_the_turn() {
        let ev = json!({ "type": "extension_error", "error": "boom" });
        assert_eq!(translate(&ev), vec![AgentUpdate::SideError("boom".into())]);
    }

    #[test]
    fn extension_ui_request_is_not_translated_here() {
        // Handled out of band (needs a reply) — translate stays silent.
        let ev = json!({ "type": "extension_ui_request", "id": "u1", "method": "confirm", "title": "Run?" });
        assert!(translate(&ev).is_empty());
    }

    #[test]
    fn unknown_and_malformed_events_are_ignored() {
        assert!(translate(&json!({ "type": "queue_update", "steering": [] })).is_empty());
        assert!(translate(&json!({})).is_empty());
        assert!(translate(&Value::Null).is_empty());
    }

    // ── session-file entries (the hybrid's GUI feed) ──

    fn msg_entry(message: Value) -> Value {
        json!({ "type": "message", "id": "e1", "parentId": null, "timestamp": "2026-07-01T00:00:00Z", "message": message })
    }

    #[test]
    fn session_user_message_is_text_plus_busy() {
        let e = msg_entry(json!({ "role": "user", "content": "fix the tests" }));
        assert_eq!(
            translate_session_entry(&e),
            vec![
                AgentUpdate::UserText("fix the tests".into()),
                AgentUpdate::Busy
            ]
        );
        // Block-array content works too.
        let e = msg_entry(json!({ "role": "user", "content": [{ "type": "text", "text": "hi" }] }));
        assert_eq!(
            translate_session_entry(&e),
            vec![AgentUpdate::UserText("hi".into()), AgentUpdate::Busy]
        );
    }

    #[test]
    fn session_assistant_message_emits_text_tools_usage_and_mode() {
        let e = msg_entry(json!({
            "role": "assistant",
            "model": "anthropic/claude-sonnet-4-5",
            "stopReason": "toolUse",
            "content": [
                { "type": "thinking", "thinking": "hmm" },
                { "type": "text", "text": "Running it." },
                { "type": "toolCall", "id": "tc1", "name": "bash", "arguments": { "command": "ls" } }
            ],
            "usage": { "input": 100, "output": 20, "cacheRead": 400, "cacheWrite": 30, "cost": 0.01 }
        }));
        assert_eq!(
            translate_session_entry(&e),
            vec![
                AgentUpdate::AssistantText("Running it.".into()),
                AgentUpdate::ToolUse {
                    id: "tc1".into(),
                    name: "bash".into(),
                    input: json!({ "command": "ls" })
                },
                AgentUpdate::Usage {
                    model: Some("anthropic/claude-sonnet-4-5".into()),
                    input_tokens: Some(100),
                    output_tokens: Some(20),
                    cached_input_tokens: None,
                    cost_usd: Some(0.01),
                    // input + output + cacheRead + cacheWrite
                    context_tokens: Some(550),
                    context_window: None,
                },
                AgentUpdate::Busy, // stopReason toolUse → more coming
            ]
        );
    }

    #[test]
    fn session_assistant_final_message_idles() {
        let e = msg_entry(json!({
            "role": "assistant",
            "stopReason": "stop",
            "content": [{ "type": "text", "text": "Done." }],
            "usage": { "input": 10, "output": 5, "totalTokens": 900 }
        }));
        let updates = translate_session_entry(&e);
        assert_eq!(updates.last(), Some(&AgentUpdate::Idle));
        // totalTokens wins as the context occupancy when present.
        assert!(updates.iter().any(|u| matches!(
            u,
            AgentUpdate::Usage {
                context_tokens: Some(900),
                ..
            }
        )));
    }

    #[test]
    fn session_tool_result_maps_to_tool_result() {
        let e = msg_entry(json!({
            "role": "toolResult",
            "toolCallId": "tc1",
            "content": [{ "type": "text", "text": "file1\nfile2" }],
            "isError": false
        }));
        assert_eq!(
            translate_session_entry(&e),
            vec![AgentUpdate::ToolResult {
                tool_use_id: "tc1".into(),
                content: "file1\nfile2".into(),
                is_error: false
            }]
        );
    }

    #[test]
    fn session_model_change_updates_the_model() {
        let e = json!({ "type": "model_change", "id": "e2", "provider": "anthropic", "modelId": "claude-opus-4-8" });
        assert_eq!(
            translate_session_entry(&e),
            vec![AgentUpdate::Usage {
                model: Some("anthropic/claude-opus-4-8".into()),
                input_tokens: None,
                output_tokens: None,
                cached_input_tokens: None,
                cost_usd: None,
                context_tokens: None,
                context_window: None,
            }]
        );
    }

    #[test]
    fn session_noise_entries_are_ignored() {
        assert!(
            translate_session_entry(&json!({ "type": "session", "id": "s", "cwd": "/x" }))
                .is_empty()
        );
        assert!(translate_session_entry(&json!({ "type": "label", "targetId": "e1" })).is_empty());
        assert!(
            translate_session_entry(&json!({ "type": "compaction", "summary": "…" })).is_empty()
        );
        assert!(
            translate_session_entry(&msg_entry(json!({ "role": "custom", "content": "x" })))
                .is_empty()
        );
    }

    #[test]
    fn pi_session_dir_encodes_cwd_like_pi_does() {
        let dirs = pi_session_dirs("/home/user/Work/repo");
        assert!(dirs
            .last()
            .unwrap()
            .ends_with(".pi/agent/sessions/--home-user-Work-repo--"));
    }

    #[test]
    fn set_model_msg_splits_provider_and_model() {
        // The RPC `set_model` wants provider + modelId as separate fields.
        assert_eq!(
            set_model_msg("anthropic/claude-sonnet-4-5"),
            Some(
                json!({ "type": "set_model", "provider": "anthropic", "modelId": "claude-sonnet-4-5" })
            )
        );
        // Only the first slash splits; the rest stays in the model id.
        assert_eq!(
            set_model_msg("openrouter/meta-llama/llama-3.1"),
            Some(
                json!({ "type": "set_model", "provider": "openrouter", "modelId": "meta-llama/llama-3.1" })
            )
        );
        // No provider prefix, or an empty half → no switch (don't send garbage).
        assert!(set_model_msg("bare-model").is_none());
        assert!(set_model_msg("/x").is_none());
        assert!(set_model_msg("x/").is_none());
    }

    // ── The generated extension ──

    #[test]
    fn the_extension_holds_what_the_session_gets() {
        let ask = "http://127.0.0.1:7787/mcp/ask/abc-123";
        let src = extension_source(Some(ask), Some("http://127.0.0.1:7/mcp?t=x"), true);
        assert!(src.contains(
            r#"const ASK_URL: string | null = "http://127.0.0.1:7787/mcp/ask/abc-123";"#
        ));
        assert!(src.contains(r#"= "http://127.0.0.1:7/mcp?t=x";"#));
        assert!(src.contains("const ASKS = true;"));
        assert!(src.contains("timeout: 900 }"));
        assert!(!src.contains("__ASK"), "nothing is left to fill in");
        assert!(!src.contains("__MCP_URL__") && !src.contains("__TOOL_SECONDS__"));
        // The tool name must match the daemon endpoint's (and Claude's native)
        // AskUserQuestion, so questions parse straight into the GUI picker.
        assert!(src.contains(r#"name: "AskUserQuestion""#));
        // A pi extension is a default-exported factory.
        assert!(src.contains("export default function"));

        let src = extension_source(Some(ask), None, false);
        assert!(src.contains("const MCP_URL: string | null = null;"));
        assert!(src.contains("const ASKS = false;"));
    }

    #[test]
    fn extension_urls_cannot_escape_the_string_literal() {
        // A hostile/odd URL is JSON-escaped into the TS literal, not spliced raw.
        let odd = r#"http://x/"; process.exit(1); ""#;
        let src = extension_source(Some(odd), Some(odd), false);
        assert!(
            src.contains(r#"const ASK_URL: string | null = "http://x/\"; process.exit(1); \"";"#)
        );
        assert!(src.contains(r#"| null = "http://x/\"; process.exit(1); \"";"#));
    }

    #[test]
    fn tui_argv_pins_session_and_loads_the_extension() {
        let argv = tui_argv(
            "pi",
            "sid-1",
            Some("anthropic/claude-sonnet-4-5"),
            Some(std::path::Path::new("/tmp/ask.ts")),
        );
        assert_eq!(
            argv,
            vec![
                "pi",
                "--session-id",
                "sid-1",
                "--model",
                "anthropic/claude-sonnet-4-5",
                "-e",
                "/tmp/ask.ts"
            ]
        );
        // Without a model / extension the flags are simply absent.
        assert_eq!(
            tui_argv("pi", "sid-1", None, None),
            vec!["pi", "--session-id", "sid-1"]
        );
    }

    #[test]
    fn a_card_names_the_tool_our_extension_asks_about() {
        let ask = |method: &str, title: &str| json!({ "method": method, "title": title });
        let source = extension_source(None, None, true);
        assert!(source.contains("`Allow ${event.toolName}?`"));
        assert_eq!(asked_tool(&ask("confirm", "Allow bash?")), Some("bash"));
        assert_eq!(asked_tool(&ask("confirm", "Allow all of it?")), None);
        assert_eq!(asked_tool(&ask("select", "Allow bash?")), None);
        assert_eq!(asked_tool(&json!({ "method": "confirm" })), None);
    }

    fn dialog(id: u64, message: &str) -> Value {
        json!({
            "type": "extension_ui_request",
            "id": id,
            "method": "confirm",
            "message": message
        })
    }

    /// A throwaway `ChildStdin` for the branches that never write to it. Pi's
    /// non-yolo dialog path only parks and surfaces; the reply goes out from the
    /// decision arm, which is not what these tests exercise.
    #[cfg(unix)]
    async fn dev_null_stdin() -> (tokio::process::Child, ChildStdin) {
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawning `cat` for a throwaway stdin");
        let stdin = child.stdin.take().expect("piped stdin");
        (child, stdin)
    }

    /// The store's pending is ONE slot and the decision arm answers the FIFO
    /// *front*, so the card must show the front too. Surfacing each new arrival
    /// (as this did) showed the user the second dialog's text and then sent
    /// their yes/no to the first — the wrong request answered with the wrong
    /// intent, silently.
    #[cfg(unix)]
    #[tokio::test]
    async fn only_the_queue_head_is_shown_when_dialogs_pile_up() {
        let (_child, mut stdin) = dev_null_stdin().await;
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let sid = "pi-dialog-head";
        store.register_managed(sid, "/w", "pi");
        let mut cur_mode = SessionMode::Responding;
        let mut acc = UsageAcc::new();
        let yolo = AtomicBool::new(false);
        let mut pending: std::collections::VecDeque<Value> = std::collections::VecDeque::new();

        for req in [dialog(1, "first"), dialog(2, "second")] {
            handle_message(
                &req,
                &store,
                &conv,
                sid,
                &mut stdin,
                &mut cur_mode,
                &mut acc,
                &yolo,
                &mut pending,
                &mut Turn::default(),
            )
            .await;
        }

        assert_eq!(pending.len(), 2, "both dialogs must stay parked");
        let state = store.get(sid).expect("session state");
        assert_eq!(state.mode, SessionMode::Approval);
        match state.pending() {
            Some(Pending::Approval { summary, .. }) => assert_eq!(
                summary.as_deref(),
                Some("first"),
                "the displayed card must be the request the decision arm will answer"
            ),
            other => panic!("expected an approval card, got {other:?}"),
        }
    }

    /// A stop withdraws the dialog without a word from Pi. What is asked after
    /// it has to be shown, or Pi waits for ever.
    #[cfg(unix)]
    #[tokio::test]
    async fn what_is_asked_after_a_stop_at_a_card_is_shown() {
        let (_child, mut stdin) = dev_null_stdin().await;
        let (store, conv) = (SessionStore::new(), ConversationStore::new());
        let sid = "pi-dialog-stop";
        store.register_managed(sid, "/w", "pi");
        let (mut cur_mode, mut acc) = (SessionMode::Responding, UsageAcc::new());
        let mut pending = std::collections::VecDeque::new();
        for event in [
            dialog(1, "first"),
            json!({ "type": "agent_end", "messages": [] }),
            dialog(2, "second"),
        ] {
            handle_message(
                &event,
                &store,
                &conv,
                sid,
                &mut stdin,
                &mut cur_mode,
                &mut acc,
                &AtomicBool::new(false),
                &mut pending,
                &mut Turn::default(),
            )
            .await;
        }
        match store.get(sid).unwrap().pending() {
            Some(Pending::Approval { summary, .. }) => {
                assert_eq!(summary.as_deref(), Some("second"));
            }
            other => panic!("expected an approval card, got {other:?}"),
        };
    }

    /// Answering one of two concurrent dialogs used to clear the card and
    /// declare `Responding` while pi was still blocked on the second: the
    /// session read "streaming" with no pending record, and the parked request
    /// lives only inside the driver, so nothing outside could answer it. The
    /// next parked dialog must take the slot instead.
    #[test]
    fn answering_one_dialog_resurfaces_the_next_instead_of_stranding_it() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let sid = "pi-dialog-resurface";
        store.register_managed(sid, "/w", "pi");
        let mut cur_mode = SessionMode::Responding;
        let mut acc = UsageAcc::new();
        let mut pending: std::collections::VecDeque<Value> =
            [dialog(1, "first"), dialog(2, "second")]
                .into_iter()
                .collect();
        surface_dialog(&store, &conv, sid, &mut cur_mode, &mut acc, &pending[0]);

        let answered = resolve_dialog(
            &store,
            &conv,
            sid,
            &mut cur_mode,
            &mut acc,
            &mut pending,
            None,
        )
        .expect("the head dialog");

        assert_eq!(answered["id"], 1, "the FIFO head is the one answered");
        assert_eq!(
            cur_mode,
            SessionMode::Approval,
            "pi is still blocked on the second dialog"
        );
        let state = store.get(sid).expect("session state");
        assert_eq!(state.mode, SessionMode::Approval);
        match state.pending() {
            Some(Pending::Approval { summary, .. }) => {
                assert_eq!(summary.as_deref(), Some("second"))
            }
            other => panic!("the next parked dialog must own the card, got {other:?}"),
        }
    }

    /// The other half: when the queue really does drain, the block is over and
    /// the card goes away — otherwise a session keeps a phantom approval.
    #[test]
    fn a_second_click_on_a_dialog_does_not_answer_the_next_one() {
        let store = SessionStore::new();
        let conv = ConversationStore::default();
        let sid = "pi-twice";
        store.register_managed(sid, "/w", "pi");
        let mut cur_mode = SessionMode::Responding;
        let mut acc = UsageAcc::new();
        let mut pending = std::collections::VecDeque::from([dialog(1, "one"), dialog(2, "two")]);
        surface_dialog(&store, &conv, sid, &mut cur_mode, &mut acc, &pending[0]);
        let shown = || {
            let state = store.get(sid).unwrap();
            Some(state.pending()?.pending_id()?.to_owned())
        };
        let first = shown().unwrap();
        let mut answer = |card: &str| {
            let (mode, acc) = (&mut cur_mode, &mut acc);
            resolve_dialog(&store, &conv, sid, mode, acc, &mut pending, Some(card))
        };
        assert_eq!(answer(&first).unwrap()["id"], 1);
        assert!(answer(&first).is_none());
        let second = shown().unwrap();
        assert_eq!(answer(&second).unwrap()["id"], 2);
        assert_eq!(shown(), None);
    }

    #[test]
    fn answering_the_last_dialog_clears_the_card() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let sid = "pi-dialog-drain";
        store.register_managed(sid, "/w", "pi");
        let mut cur_mode = SessionMode::Responding;
        let mut acc = UsageAcc::new();
        let mut pending: std::collections::VecDeque<Value> =
            [dialog(1, "only")].into_iter().collect();
        surface_dialog(&store, &conv, sid, &mut cur_mode, &mut acc, &pending[0]);

        resolve_dialog(
            &store,
            &conv,
            sid,
            &mut cur_mode,
            &mut acc,
            &mut pending,
            None,
        )
        .expect("the head dialog");

        assert_eq!(cur_mode, SessionMode::Responding);
        let state = store.get(sid).expect("session state");
        assert_eq!(state.mode, SessionMode::Responding);
        assert!(state.pending().is_none());
    }
}
