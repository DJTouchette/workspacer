//! Codex adapter — translate `codex app-server` notifications into claudemon's
//! session model.
//!
//! Codex's app server speaks JSON-RPC 2.0. We run it as a WebSocket daemon
//! (`codex app-server --listen ws://127.0.0.1:<port>`) rather than over stdio,
//! because a plain-TCP ws endpoint is the one transport a live TUI
//! (`codex --remote ws://…`) and our RPC client can *share* — so the session is
//! a **hybrid** (GUI + Term), like the OpenCode `serve` + `attach` pairing.
//! (`--listen unix://` is gated in current Codex builds and the `remote-control`
//! daemon needs the standalone installer, so ws is the portable choice — and
//! works on Windows too, unlike the unix-socket paths.)
//!
//! Ownership is TUI-first: the native TUI (`codex --remote`, in a PTY = the Term
//! view) creates and runs the session's thread — a real, "running", resumable
//! rollout — and our RPC client discovers it (`thread/loaded/list`) and *rejoins*
//! it (`thread/resume`, which subscribes us to the live stream). The reverse (RPC
//! `thread/start` + TUI `resume`) fails: a just-started thread has no rollout, so
//! `resume` errors with "no rollout found for thread id …". Once rejoined we
//! `turn/start` each GUI prompt (or `turn/steer` it into the running turn) and
//! consume the streamed notifications: `turn/started|completed|failed`,
//! `item/started|completed` (commandExecution / fileChange / mcpToolCall / …),
//! `item/agentMessage/delta` (streamed text), `thread/tokenUsage/updated`, and
//! answer every server request: approvals (`item/*/requestApproval`, MCP
//! tool-call elicitations) and questions (`item/tool/requestUserInput`) park
//! for the user, anything else is answered at once — or, in a hybrid session,
//! left to the TUI (see `handle_server_request`).
//!
//! The pure `translate(method, params)` is unit-tested; the live ws client
//! needs a real `codex` binary to validate end-to-end.

use crate::background_process::BackgroundCommand;
use crate::child_env::SanitizeChildEnvironment;
use std::collections::{HashMap, HashSet, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::Context;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::mpsc;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

use super::elicitation::{self, ElicitationForm, ElicitationReply, FormError};
use super::SpawnExtras;
use super::{apply_updates, note_user_send, set_mode, AgentUpdate, Facade, ModelInfo, UsageAcc};
use crate::protocol::Signal;
use crate::session::conversation::{AsyncQuestion, ConversationItem};
use crate::session::state::{
    Pending, PendingOption, PendingOwner, PendingQuestion, PendingWrite, SessionMode,
    SubagentStatus, SubagentUpdate,
};
use crate::session::store::{ManagedSessionControl, SessionControlAction};
use crate::session::{
    ConversationStore, Delivery, ManagedAnswer, ManagedDecision, ManagedPrompt, MessageSender,
    SessionStore,
};
use crate::wrapper::pty;

/// Translate one Codex app-server message (`method` + `params`) into typed
/// updates. Pure and total: unknown methods / missing fields yield an
/// empty/partial result.
pub fn translate(method: &str, params: &Value) -> Vec<AgentUpdate> {
    let mut out = Vec::new();
    match method {
        "turn/started" => out.push(AgentUpdate::Busy),
        // A FAILED turn arrives here, not on `turn/failed`. The app-server
        // protocol has no `turn/failed` notification at all (checked against
        // `codex app-server generate-json-schema`): every turn ends on
        // `turn/completed`, carrying `turn.status` ∈ {completed, interrupted,
        // failed, inProgress} and, when failed, a `turn.error.message`.
        // Translating this to a bare `Idle` discarded the whole failure — an
        // API-rejected turn (a wrong model id, an auth or quota refusal) left
        // the session sitting idle with no assistant text, no error, and
        // nothing anywhere saying why. That is what made a delivered-and-
        // rejected dispatch indistinguishable from a message that never
        // arrived. `Idle` still follows the error, so the turn is over either
        // way.
        "turn/completed" => {
            if let Some(msg) = turn_failure(params) {
                out.push(AgentUpdate::Error(msg));
            }
            out.push(AgentUpdate::Idle);
        }
        // `error` is the app-server's out-of-band failure notification
        // (`{ error: TurnError, threadId, turnId, willRetry }`) — a retryable
        // one is noise, so only a terminal one is surfaced. It does NOT end
        // the turn (the `turn/completed` above does), hence no `Idle` here.
        "error" if params.get("willRetry").and_then(Value::as_bool) != Some(true) => {
            if let Some(msg) = error_message(params.get("error")) {
                out.push(AgentUpdate::Error(msg));
            }
        }
        // Kept for older app-servers that may still send it. Harmless where
        // the method does not exist, and the vocabulary is version-fragile
        // enough (see the model-list note in the providers doc) that dropping
        // a handler for a build we cannot check is not worth the saving.
        "turn/failed" => {
            let msg = error_message(params.get("error"))
                .or_else(|| {
                    params
                        .get("message")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "turn failed".to_string());
            out.push(AgentUpdate::Error(msg));
            out.push(AgentUpdate::Idle);
        }
        // Streamed assistant text. Command-output deltas are skipped (kept out
        // of the conversation to avoid noise); reasoning has its own arms below.
        "item/agentMessage/delta" => {
            if let Some(text) = params
                .get("delta")
                .and_then(Value::as_str)
                .or_else(|| params.get("text").and_then(Value::as_str))
            {
                if !text.is_empty() {
                    out.push(AgentUpdate::AssistantText(text.to_string()));
                }
            }
        }
        "item/started" | "item/completed" => {
            if let Some(item) = params.get("item") {
                translate_item(method, item, &mut out);
            }
        }
        // Reasoning summary text, streamed into a reasoning item keyed by the
        // codex item id. A new summary part (`summaryIndex` > 0) starts a new
        // paragraph of the same item. Raw reasoning (`item/reasoning/
        // textDelta`) is deliberately not streamed: the summary is what codex
        // shows, and raw content only stands in on the completed item when
        // no summary exists.
        "item/reasoning/summaryTextDelta" => {
            if let (Some(item_id), Some(delta)) = (
                params.get("itemId").and_then(Value::as_str),
                params.get("delta").and_then(Value::as_str),
            ) {
                if !delta.is_empty() {
                    out.push(AgentUpdate::Reasoning {
                        item_id: item_id.to_string(),
                        text: delta.to_string(),
                        complete: false,
                    });
                }
            }
        }
        "item/reasoning/summaryPartAdded" => {
            let later_part = params
                .get("summaryIndex")
                .and_then(Value::as_i64)
                .is_some_and(|i| i > 0);
            if let Some(item_id) = params.get("itemId").and_then(Value::as_str) {
                if later_part {
                    out.push(AgentUpdate::Reasoning {
                        item_id: item_id.to_string(),
                        text: "\n\n".to_string(),
                        complete: false,
                    });
                }
            }
        }
        // Deprecated twin of the `contextCompaction` item, still sent by
        // older app-servers (0.159 no longer forwards it to v2 clients). Kept
        // as a boundary only when the item did not already record one.
        "thread/compacted" => out.push(AgentUpdate::Compacted {
            trigger: None,
            pre_tokens: None,
            post_tokens: None,
            legacy: true,
        }),
        "thread/started" => {
            if let Some(update) = subagent_from_thread(params) {
                out.push(AgentUpdate::Subagent(update));
            }
        }
        "thread/tokenUsage/updated" => {
            // Current wire (`ThreadTokenUsage`): `{ tokenUsage: { total: {…},
            // last: {…}, modelContextWindow } }` where total/last are camelCase
            // `TokenUsageBreakdown`s. `total` is CUMULATIVE across the whole
            // thread; `last` is the most recent request — i.e. what's actually
            // occupying the context window right now. Older builds sent a flat
            // snake_case `usage` object, but that shape has no current-request
            // numerator: its counters remain valid for billing only.
            let tu = params
                .get("tokenUsage")
                .or_else(|| params.get("usage"))
                .unwrap_or(params);
            let pick = |v: &Value, keys: [&str; 2]| {
                keys.iter().find_map(|k| v.get(*k).and_then(Value::as_u64))
            };
            let total = tu.get("total");
            let last = tu.get("last");
            // Cumulative session totals, for the tokens readout.
            let input = total
                .and_then(|t| pick(t, ["inputTokens", "input_tokens"]))
                .or_else(|| pick(tu, ["input_tokens", "inputTokens"]));
            let output = total
                .and_then(|t| pick(t, ["outputTokens", "output_tokens"]))
                .or_else(|| pick(tu, ["output_tokens", "outputTokens"]));
            // Cache-read subset of the cumulative input — the cost estimate
            // bills it at the (10×-cheaper) cached rate.
            let cached_input = total
                .and_then(|t| pick(t, ["cachedInputTokens", "cached_input_tokens"]))
                .or_else(|| pick(tu, ["cached_input_tokens", "cachedInputTokens"]));
            if input.is_some() || output.is_some() {
                // Context occupancy: the LAST request's INPUT side (never the
                // cumulative total — that pins the meter at 100% within a few
                // turns). Input-side (which already includes the cached subset)
                // rather than the request's totalTokens: the total also counts
                // output AND reasoning tokens, and reasoning doesn't carry
                // forward into the window — a high-effort turn inflated the
                // gauge by thousands of phantom tokens. Same convention as the
                // Claude paths (input + cache). Never promote the legacy flat
                // cumulative counters into this gauge: 230k cumulative tokens
                // against a 272k window is not an 84.6%-full current context.
                let context_tokens = last.and_then(|l| {
                    pick(l, ["inputTokens", "input_tokens"])
                        .or_else(|| pick(l, ["totalTokens", "total_tokens"]))
                });
                let context_window = [tu, params].iter().find_map(|v| {
                    v.get("modelContextWindow")
                        .or_else(|| v.get("model_context_window"))
                        .and_then(Value::as_u64)
                });
                out.push(AgentUpdate::Usage {
                    model: None,
                    input_tokens: input,
                    output_tokens: output,
                    cached_input_tokens: cached_input,
                    cost_usd: None,
                    context_tokens,
                    context_window,
                });
                // One request per token report: what keeps OpenAI's prompt
                // cache alive. Its lifetime is never on the wire.
                if let Some(context_tokens) = context_tokens.filter(|t| *t > 0) {
                    out.push(AgentUpdate::ApiRequest {
                        at_ms: None,
                        message_id: None,
                        ttl_seconds: None,
                        context_tokens,
                        model: None,
                    });
                }
            }
        }
        // Thread settings changed — by our own `thread/settings/update` (live
        // model switch) or by the user in the TUI (`/model`). Either way the
        // model on the status line follows the thread's truth.
        "thread/settings/updated" => {
            // Codex echoes the whole `threadSettings` block, so this confirms an
            // effort switch we requested AND one the user made in the TUI.
            if let Some(effort) = params
                .get("threadSettings")
                .and_then(|s| s.get("effort"))
                .and_then(Value::as_str)
            {
                out.push(AgentUpdate::Effort(effort.to_string()));
            }
            let model = params
                .get("threadSettings")
                .and_then(|s| s.get("model"))
                .and_then(Value::as_str);
            if let Some(m) = model {
                out.push(AgentUpdate::Usage {
                    model: Some(m.to_string()),
                    input_tokens: None,
                    output_tokens: None,
                    cached_input_tokens: None,
                    cost_usd: None,
                    context_tokens: None,
                    context_window: None,
                });
            }
        }
        // Account 5h/7d rate-limit windows (`RateLimitSnapshot`) — same meaning
        // as Claude's statusLine rate_limits, so they land in the same fields.
        "account/rateLimits/updated" => {
            let snap = params.get("rateLimits").unwrap_or(params);
            if let Some(u) = super::rate_limits_from(snap) {
                out.push(u);
            }
        }
        "turn/plan/updated" => {
            if let Some(plan) = super::plan_from_value(params) {
                out.push(AgentUpdate::Plan(plan));
            }
        }
        "item/commandExecution/requestApproval" => {
            let cmd = command_text(params);
            out.push(AgentUpdate::PermissionPending {
                id: None, // carried out of band as the JSON-RPC request id
                tool: Some("command".into()),
                summary: cmd,
                raw: params.clone(),
            });
        }
        // Additional sandbox permissions for the rest of the turn (network,
        // extra writable roots). Its answer is NOT a `{decision}`: it is the
        // granted subset of what was asked — see `approval_result`.
        "item/permissions/requestApproval" => {
            let summary = params
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| {
                    params
                        .get("permissions")
                        .filter(|p| !p.is_null())
                        .map(Value::to_string)
                });
            out.push(AgentUpdate::PermissionPending {
                id: None,
                tool: Some("permissions".into()),
                summary,
                raw: params.clone(),
            });
        }
        "item/fileChange/requestApproval" => {
            let path = params
                .get("path")
                .and_then(Value::as_str)
                .or_else(|| {
                    params
                        .get("item")
                        .and_then(|i| i.get("path"))
                        .and_then(Value::as_str)
                })
                .map(str::to_owned);
            out.push(AgentUpdate::PermissionPending {
                id: None,
                tool: Some("file change".into()),
                summary: path,
                raw: params.clone(),
            });
        }
        _ => {}
    }
    // Review-mode and proposed-plan items (see `codex_extras`).
    out.extend(super::codex_extras::translate(method, params));
    out
}

/// Map a started/completed `item` to tool updates. `item/started` emits the
/// [`AgentUpdate::ToolUse`] (so a tool isn't recorded twice) and
/// `item/completed` emits the matching [`AgentUpdate::ToolResult`] — the
/// completed `ThreadItem` carries the output fields (`aggregatedOutput` /
/// `exitCode` / mcp `result`), which never appear on the started one.
/// Assistant text arrives via `item/agentMessage/delta`, so completed
/// agentMessage items are not re-emitted — except an async one, which never
/// streams (see [`async_agent_message`]).
fn translate_item(method: &str, item: &Value, out: &mut Vec<AgentUpdate>) {
    let ty = item
        .get("type")
        .and_then(Value::as_str)
        .or_else(|| item.get("itemType").and_then(Value::as_str))
        .unwrap_or("");
    // Plan / todo-list updates arrive as a dedicated item and, unlike tool
    // uses, are meaningful on BOTH item/started and item/completed (the latter
    // carries the final statuses) — last-write-wins, so honor either. The exact
    // item type name isn't nailed down across Codex builds, so accept the
    // plausible spellings and lean on `plan_from_value` to confirm real steps.
    if matches!(ty, "todoList" | "todo_list" | "plan" | "planUpdate") {
        if let Some(plan) = super::plan_from_value(item) {
            out.push(AgentUpdate::Plan(plan));
        }
        return;
    }
    if ty == "subAgentActivity" {
        if let Some(update) = subagent_from_activity(item) {
            out.push(AgentUpdate::Subagent(update));
        }
        return;
    }
    // `ThreadItem::ContextCompaction {id}` (0.159): started = compacting,
    // completed = the boundary. Codex does not say what triggered it or how
    // big the context was.
    if ty == "contextCompaction" {
        out.push(match method {
            "item/started" => AgentUpdate::Compacting(true),
            _ => AgentUpdate::Compacted {
                trigger: None,
                pre_tokens: None,
                post_tokens: None,
                legacy: false,
            },
        });
        return;
    }
    // `ThreadItem::Reasoning {id, summary[], content[]}`. Its text normally
    // streams first (`item/reasoning/summaryTextDelta`); the completed item
    // is the whole block, kept only when nothing streamed for its id. The
    // summary is preferred; raw `content` only stands in when there is no
    // summary at all (raw reasoning is opt-in on codex's side).
    if ty == "reasoning" {
        if method == "item/completed" {
            let join = |key: &str| {
                item.get(key)
                    .and_then(Value::as_array)
                    .map(|parts| {
                        parts
                            .iter()
                            .filter_map(Value::as_str)
                            .filter(|p| !p.trim().is_empty())
                            .collect::<Vec<_>>()
                            .join("\n\n")
                    })
                    .unwrap_or_default()
            };
            let summary = join("summary");
            let text = if summary.is_empty() {
                join("content")
            } else {
                summary
            };
            let id = item.get("id").and_then(Value::as_str).unwrap_or("");
            if !text.is_empty() && !id.is_empty() {
                out.push(AgentUpdate::Reasoning {
                    item_id: id.to_string(),
                    text,
                    complete: true,
                });
            }
        }
        return;
    }
    if ty == "collabAgentToolCall" {
        out.extend(
            subagents_from_collab_item(item)
                .into_iter()
                .map(AgentUpdate::Subagent),
        );
    }
    let id = item
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    match method {
        "item/started" => translate_item_started(ty, id, item, out),
        "item/completed" => translate_item_completed(ty, id, item, out),
        _ => {}
    }
}

fn translate_item_started(ty: &str, id: String, item: &Value, out: &mut Vec<AgentUpdate>) {
    match ty {
        "commandExecution" => {
            let input = item
                .get("command")
                .cloned()
                .map(|c| json!({ "command": c }))
                .unwrap_or(Value::Null);
            out.push(AgentUpdate::ToolUse {
                id,
                name: "shell".into(),
                input,
            });
        }
        "fileChange" => {
            out.push(AgentUpdate::ToolUse {
                id,
                name: "apply_patch".into(),
                input: file_change_input(item),
            });
        }
        "mcpToolCall" => {
            let name = item
                .get("tool")
                .and_then(Value::as_str)
                .or_else(|| item.get("name").and_then(Value::as_str))
                .unwrap_or("mcp")
                .to_string();
            let input = item
                .get("arguments")
                .or_else(|| item.get("input"))
                .cloned()
                .unwrap_or(Value::Null);
            out.push(AgentUpdate::ToolUse { id, name, input });
        }
        "webSearch" => {
            let input = item
                .get("query")
                .cloned()
                .map(|q| json!({ "query": q }))
                .unwrap_or(Value::Null);
            out.push(AgentUpdate::ToolUse {
                id,
                name: "web_search".into(),
                input,
            });
        }
        "collabAgentToolCall" => {
            let tool = item.get("tool").and_then(Value::as_str).unwrap_or("agent");
            out.push(AgentUpdate::ToolUse {
                id,
                name: if tool == "spawnAgent" {
                    "Agent".into()
                } else {
                    "codex_agent".into()
                },
                input: collab_input(item),
            });
        }
        _ => {}
    }
}

/// An `agentMessage` item Codex injected *whole* rather than streamed — the
/// `request_user_input_async` / `send_message_to_user_async` tools (0.153+)
/// emit it as `item/started` + `item/completed` with `delivery: "async"` and
/// no `item/agentMessage/delta` at all, so unlike an ordinary message it is
/// only ever visible here. Its `questions` do NOT block the turn: the user
/// answers with an ordinary message (`turn/steer` while the turn runs). `text`
/// is Codex's own plain rendering of the questions, kept for clients that
/// ignore the structured list.
fn async_agent_message(id: String, item: &Value) -> Option<AgentUpdate> {
    let delivery = item.get("delivery").and_then(Value::as_str)?;
    if !delivery.eq_ignore_ascii_case("async") {
        return None;
    }
    let text = item
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let questions: Vec<AsyncQuestion> = item
        .get("questions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|q| {
            let title = q.get("title").and_then(Value::as_str)?.trim();
            (!title.is_empty()).then(|| AsyncQuestion {
                title: title.to_string(),
                options: q
                    .get("options")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect(),
            })
        })
        .collect();
    if questions.is_empty() {
        return (!text.is_empty()).then_some(AgentUpdate::AssistantText(text));
    }
    Some(AgentUpdate::AssistantQuestions {
        text,
        questions,
        item_id: (!id.is_empty()).then_some(id),
    })
}

/// Map a completed item to the `ToolResult` joined to the started `ToolUse` by
/// item id, normalizing the per-type output fields the same way the rollout
/// path's `function_output_text` does (plain display text + an error flag).
fn translate_item_completed(ty: &str, id: String, item: &Value, out: &mut Vec<AgentUpdate>) {
    // `CommandExecutionStatus` / `PatchApplyStatus` / `McpToolCallStatus`:
    // inProgress | completed | failed (| declined). A decline is surfaced as an
    // error so the card doesn't render as a silent success.
    let failed = matches!(
        item.get("status").and_then(Value::as_str).unwrap_or(""),
        "failed" | "declined"
    );
    match ty {
        // Streamed messages already arrived as deltas; only an async one has
        // to be emitted from the completed item.
        "agentMessage" => out.extend(async_agent_message(id, item)),
        "commandExecution" => {
            let mut content = item
                .get("aggregatedOutput")
                .or_else(|| item.get("output"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let exit_code = item.get("exitCode").and_then(Value::as_i64);
            if content.is_empty() {
                if let Some(code) = exit_code {
                    content = format!("exit code {code}");
                }
            }
            out.push(AgentUpdate::ToolResult {
                tool_use_id: id,
                content,
                is_error: failed || exit_code.is_some_and(|c| c != 0),
            });
        }
        "fileChange" => {
            // Summarize the patch outcome per file, mirroring the rollout
            // path's "Success. Updated the following files:\nM path" shape.
            let lines: Vec<String> = item
                .get("changes")
                .and_then(Value::as_array)
                .map(|changes| {
                    changes
                        .iter()
                        .filter_map(|c| {
                            let path = c.get("path").and_then(Value::as_str)?;
                            let mark = match c.get("kind").and_then(Value::as_str) {
                                Some("add") => "A",
                                Some("delete") => "D",
                                _ => "M",
                            };
                            Some(format!("{mark} {path}"))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let content = if failed {
                format!("Patch failed:\n{}", lines.join("\n"))
            } else if lines.is_empty() {
                "Success.".to_string()
            } else {
                format!(
                    "Success. Updated the following files:\n{}",
                    lines.join("\n")
                )
            };
            out.push(AgentUpdate::ToolResult {
                tool_use_id: id,
                content,
                is_error: failed,
            });
        }
        "mcpToolCall" => {
            let (content, is_error) = mcp_result_text(item);
            out.push(AgentUpdate::ToolResult {
                tool_use_id: id,
                content,
                is_error: failed || is_error,
            });
        }
        "webSearch" => {
            // No result payload on the wire — the empty result still marks the
            // call complete in the GUI card.
            out.push(AgentUpdate::ToolResult {
                tool_use_id: id,
                content: String::new(),
                is_error: false,
            });
        }
        "collabAgentToolCall" => {
            let (content, is_error) = collab_result_text(item);
            out.push(AgentUpdate::ToolResult {
                tool_use_id: id,
                content,
                is_error,
            });
        }
        _ => {}
    }
}

fn subagent_from_thread(params: &Value) -> Option<SubagentUpdate> {
    let thread = params.get("thread").unwrap_or(params);
    thread.get("parentThreadId").and_then(Value::as_str)?;
    let id = thread.get("id").and_then(Value::as_str)?.to_string();
    let agent_type = thread
        .get("agentRole")
        .and_then(Value::as_str)
        .or_else(|| thread.get("agentNickname").and_then(Value::as_str))
        .map(str::to_string);
    let description = thread
        .get("name")
        .and_then(Value::as_str)
        .or_else(|| thread.get("preview").and_then(Value::as_str))
        .map(trimmed_summary);
    // `Thread.model` is the child's configured/latest persisted model. Do not
    // use the collab tool call's `model`: the app-server schema defines that
    // as a requested model, which is not proof it became effective.
    let model = thread
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);
    Some(SubagentUpdate {
        id,
        agent_type,
        status: SubagentStatus::Running,
        description,
        tool_use_id: None,
        model,
        last_tool_name: None,
        last_tool_summary: None,
    })
}

fn subagent_from_activity(item: &Value) -> Option<SubagentUpdate> {
    let id = item
        .get("agentThreadId")
        .and_then(Value::as_str)?
        .to_string();
    let kind = item.get("kind").and_then(Value::as_str).unwrap_or("");
    let agent_path = item.get("agentPath").and_then(Value::as_str);
    Some(SubagentUpdate {
        id,
        agent_type: agent_path.and_then(agent_type_from_path),
        status: match kind {
            "started" | "interacted" => SubagentStatus::Running,
            _ => SubagentStatus::Complete,
        },
        description: agent_path.map(trimmed_summary),
        tool_use_id: None,
        model: None,
        last_tool_name: Some(format!("subagent {kind}")),
        last_tool_summary: None,
    })
}

fn subagents_from_collab_item(item: &Value) -> Vec<SubagentUpdate> {
    let tool = item
        .get("tool")
        .and_then(Value::as_str)
        .unwrap_or("agent")
        .to_string();
    let tool_use_id = item.get("id").and_then(Value::as_str).map(str::to_string);
    let prompt = item
        .get("prompt")
        .and_then(Value::as_str)
        .map(trimmed_summary);
    if let Some(states) = item.get("agentsStates").and_then(Value::as_object) {
        if !states.is_empty() {
            return states
                .iter()
                .map(|(id, state)| SubagentUpdate {
                    id: id.clone(),
                    agent_type: Some("codex".to_string()),
                    status: collab_agent_status(state),
                    description: prompt.clone(),
                    tool_use_id: (tool == "spawnAgent")
                        .then(|| tool_use_id.clone())
                        .flatten(),
                    // This item only exposes a requested model. The child
                    // thread's `thread/started` event supplies its actual
                    // configured model when available.
                    model: None,
                    last_tool_name: Some(tool.clone()),
                    last_tool_summary: state
                        .get("message")
                        .and_then(Value::as_str)
                        .map(trimmed_summary),
                })
                .collect();
        }
    }
    item.get("receiverThreadIds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|id| SubagentUpdate {
            id: id.to_string(),
            agent_type: Some("codex".to_string()),
            status: collab_tool_status(item),
            description: prompt.clone(),
            tool_use_id: (tool == "spawnAgent")
                .then(|| tool_use_id.clone())
                .flatten(),
            model: None,
            last_tool_name: Some(tool.clone()),
            last_tool_summary: None,
        })
        .collect()
}

fn collab_agent_status(state: &Value) -> SubagentStatus {
    match state.get("status").and_then(Value::as_str).unwrap_or("") {
        "pendingInit" | "running" | "inProgress" => SubagentStatus::Running,
        _ => SubagentStatus::Complete,
    }
}

fn collab_tool_status(item: &Value) -> SubagentStatus {
    match item.get("status").and_then(Value::as_str).unwrap_or("") {
        "inProgress" => SubagentStatus::Running,
        _ => SubagentStatus::Complete,
    }
}

fn collab_input(item: &Value) -> Value {
    let mut input = json!({
        "tool": item.get("tool").cloned().unwrap_or(Value::Null),
        "receiverThreadIds": item.get("receiverThreadIds").cloned().unwrap_or(Value::Null),
    });
    for key in ["prompt", "model", "reasoningEffort"] {
        if let Some(value) = item.get(key) {
            input[key] = value.clone();
        }
    }
    input
}

fn collab_result_text(item: &Value) -> (String, bool) {
    let status = item.get("status").and_then(Value::as_str).unwrap_or("");
    let tool = item.get("tool").and_then(Value::as_str).unwrap_or("agent");
    let mut lines = Vec::new();
    if let Some(states) = item.get("agentsStates").and_then(Value::as_object) {
        for (id, state) in states {
            let state_status = state
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let message = state
                .get("message")
                .and_then(Value::as_str)
                .map(trimmed_summary);
            lines.push(match message {
                Some(message) => format!("{id}: {state_status} — {message}"),
                None => format!("{id}: {state_status}"),
            });
        }
    }
    let content = if lines.is_empty() {
        format!("{tool} {status}")
    } else {
        lines.join("\n")
    };
    let failed = matches!(status, "failed" | "interrupted")
        || item
            .get("agentsStates")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|states| states.values())
            .any(|state| {
                matches!(
                    state.get("status").and_then(Value::as_str).unwrap_or(""),
                    "errored" | "notFound"
                )
            });
    (content, failed)
}

fn agent_type_from_path(path: &str) -> Option<String> {
    let last = path.rsplit('/').next().unwrap_or(path);
    let stem = last
        .strip_suffix(".md")
        .or_else(|| last.strip_suffix(".json"))
        .unwrap_or(last)
        .trim();
    (!stem.is_empty()).then(|| stem.to_string())
}

fn trimmed_summary(s: &str) -> String {
    const MAX: usize = 180;
    let single_line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.chars().count() <= MAX {
        return single_line;
    }
    single_line.chars().take(MAX).collect()
}

/// The ToolUse input for a `fileChange` item. Modern wire (`FileUpdateChange`):
/// `changes: [{ path, kind, diff }]` where `diff` is that file's unified patch.
/// Surface the first path as the headline `path`, the concatenated patches as
/// `diff` (what the GUI's inline diff renders), and the raw `changes` for
/// multi-file awareness. Older builds that sent a bare `path` still work.
fn file_change_input(item: &Value) -> Value {
    if let Some(changes) = item.get("changes").and_then(Value::as_array) {
        let path = changes
            .iter()
            .find_map(|c| c.get("path").and_then(Value::as_str));
        let diff = changes
            .iter()
            .filter_map(|c| c.get("diff").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        let mut input = json!({ "path": path, "changes": changes });
        if !diff.is_empty() {
            input["diff"] = json!(diff);
        }
        return input;
    }
    json!({ "path": item.get("path").cloned().unwrap_or(Value::Null) })
}

/// Pull the human-readable message out of a `TurnError`
/// (`{ message, additionalDetails?, codexErrorInfo? }`). `data` is accepted as
/// an alias because a JSON-RPC error object spells the same thing that way,
/// and both shapes reach this helper.
fn error_message(err: Option<&Value>) -> Option<String> {
    let err = err?;
    let msg = err
        .get("message")
        .or_else(|| err.get("data"))
        .and_then(Value::as_str)?
        .trim();
    if msg.is_empty() {
        return None;
    }
    Some(msg.to_string())
}

/// The failure message of a `turn/completed` whose turn FAILED, or `None` for
/// a turn that completed or was interrupted.
///
/// Keyed on the error being present rather than on `status == "failed"`: the
/// status is a closed enum today, but an error attached under a spelling this
/// build does not know still has to be shown rather than swallowed. An
/// interrupt is not a failure and carries no error, so it stays quiet.
fn turn_failure(params: &Value) -> Option<String> {
    let turn = params.get("turn")?;
    let msg = error_message(turn.get("error"));
    if msg.is_none() && turn.get("status").and_then(Value::as_str) == Some("failed") {
        // Failed with no message attached — still worth saying so, since the
        // alternative is a session that answers nothing and explains nothing.
        return Some("turn failed".to_string());
    }
    msg
}

/// Flatten a completed `mcpToolCall`'s `result` / `error` into display text +
/// an error flag. The result is an MCP `CallToolResult`: `content` is a list of
/// content items whose text parts carry `text`; `structuredContent` is the
/// typed alternative.
fn mcp_result_text(item: &Value) -> (String, bool) {
    if let Some(msg) = item
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
    {
        return (msg.to_string(), true);
    }
    let Some(result) = item.get("result").filter(|r| !r.is_null()) else {
        return (String::new(), false);
    };
    if let Some(parts) = result.get("content").and_then(Value::as_array) {
        let text = parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        if !text.is_empty() {
            return (text, false);
        }
    }
    if let Some(sc) = result.get("structuredContent").filter(|v| !v.is_null()) {
        return (sc.to_string(), false);
    }
    (result.to_string(), false)
}

/// The command string for an approval request, whether it's a plain string or a
/// list of argv parts.
fn command_text(params: &Value) -> Option<String> {
    let cmd = params
        .get("command")
        .or_else(|| params.get("item").and_then(|i| i.get("command")))?;
    match cmd {
        Value::String(s) => Some(s.clone()),
        Value::Array(parts) => Some(
            parts
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" "),
        ),
        _ => None,
    }
}

/// A server→client request parked while the user decides: the JSON-RPC request
/// id (what the answer must name), the thread and turn it belongs to, and what
/// to show, so a request queued *behind* the surfaced one can be re-surfaced
/// when it reaches the head of the FIFO. Mirrors `claude_stream::ParkedCanUse`.
#[derive(Debug)]
struct ParkedRequest {
    id: Value,
    /// `threadId` / `turnId` from the request params: a turn that ends voids
    /// its requests, and a thread runs one turn at a time.
    thread_id: Option<String>,
    turn_id: Option<String>,
    /// Answer it automatically with nothing at this moment — a non-blocking
    /// `requestUserInput` (`isBlocking: false`), as codex's own TUI does.
    deadline: Option<std::time::Instant>,
    kind: ParkedKind,
}

#[derive(Debug)]
enum ParkedKind {
    /// A `*/requestApproval`, or an MCP tool-call approval elicitation.
    /// `method` picks the answer shape (see [`approval_result`]).
    Approval {
        method: String,
        tool: Option<String>,
        summary: Option<String>,
        raw: Value,
    },
    /// `item/tool/requestUserInput` (Plan mode's questions). `wire` keeps
    /// Codex's questions, whose ids key the answer; `card` is the same
    /// questions in the shape Claude's AskUserQuestion parks, so every client
    /// renders them with the card it already has.
    Question {
        wire: Vec<Value>,
        card: Vec<PendingQuestion>,
        raw: Value,
    },
    /// A form- or url-mode `mcpServer/elicitation/request`, shown on the
    /// same question card (see `providers::elicitation`): `form` is the
    /// answer key that turns the `/answer` into `{action, content}`.
    Form {
        form: ElicitationForm,
        card: Vec<PendingQuestion>,
        raw: Value,
    },
}

/// The driver's server→client request state: the FIFO of requests waiting on
/// the user, plus the unsupported methods already logged (each is logged once,
/// then answered quietly).
///
/// ONE queue for approvals and questions, because the store's pending slot is
/// one card: whatever is at the head is what the user sees, and an answer of
/// the wrong kind for the head (an `/approve` while a question shows) is
/// dropped rather than aimed at a request the user cannot see.
#[derive(Debug, Default)]
struct ServerRequests {
    queue: VecDeque<ParkedRequest>,
    unsupported_logged: HashSet<String>,
}

/// How long a non-blocking `requestUserInput` waits before it is answered with
/// nothing — codex's TUI gives it a 60s hidden grace plus a 60s visible
/// countdown (`tui/src/bottom_pane/request_user_input`), then submits empty
/// answers. A blocking one waits for the user however long that takes.
const NON_BLOCKING_QUESTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Surface a parked request as the session's pending card. The store's pending
/// is a single slot, so only the FIFO *head* is ever displayed — later requests
/// wait parked and are re-surfaced by [`surface_next`] when the head is
/// answered, keeping the displayed card and the answered request in sync.
fn surface_parked(
    store: &SessionStore,
    session_id: &str,
    cur_mode: &mut SessionMode,
    parked: &ParkedRequest,
) {
    let (mode, pending) = match &parked.kind {
        ParkedKind::Approval {
            tool, summary, raw, ..
        } => (
            SessionMode::Approval,
            Pending::Approval {
                tool: tool.clone(),
                summary: summary.clone(),
                raw: raw.clone(),
            },
        ),
        ParkedKind::Question { card, raw, .. } | ParkedKind::Form { card, raw, .. } => (
            SessionMode::Question,
            Pending::Question {
                questions: card.clone(),
                raw: raw.clone(),
            },
        ),
    };
    set_mode(
        store,
        session_id,
        mode,
        PendingWrite::Park(PendingOwner::Primary, pending),
        cur_mode,
    );
}

/// Show the new FIFO head, or — when the queue is empty — release the card.
/// The mode released to follows the turn: `Responding` while one runs,
/// `Input` when none does (a request outlived its turn, or the server cleared
/// it after the turn ended), never "streaming" for a session that is idle.
fn surface_next(
    store: &SessionStore,
    session_id: &str,
    requests: &ServerRequests,
    cur_mode: &mut SessionMode,
    turn_running: bool,
) {
    match requests.queue.front() {
        Some(next) => surface_parked(store, session_id, cur_mode, next),
        None => set_mode(
            store,
            session_id,
            if turn_running {
                SessionMode::Responding
            } else {
                SessionMode::Input
            },
            PendingWrite::Resolve(PendingOwner::Primary),
            cur_mode,
        ),
    }
}

/// Park a request at the back of the FIFO and make sure the head is on the
/// card. A request from an earlier turn of the SAME thread is stale by
/// definition (a thread runs one turn at a time — we missed that turn's end),
/// so it is dropped rather than left blocking the head forever.
fn park_request(
    store: &SessionStore,
    session_id: &str,
    requests: &mut ServerRequests,
    cur_mode: &mut SessionMode,
    parked: ParkedRequest,
) {
    if let (Some(thread), Some(turn)) = (parked.thread_id.clone(), parked.turn_id.clone()) {
        requests.queue.retain(|r| {
            let stale = r.thread_id.as_deref() == Some(thread.as_str())
                && r.turn_id.as_deref().is_some_and(|t| t != turn);
            if stale {
                tracing::debug!(session = %session_id, request = %r.id, "codex: dropped a request from an ended turn");
            }
            !stale
        });
    }
    let mut parked = parked;
    let pid = pending_id(&parked.id);
    let raw = match &mut parked.kind {
        ParkedKind::Approval { raw, .. }
        | ParkedKind::Question { raw, .. }
        | ParkedKind::Form { raw, .. } => raw,
    };
    if let Some(obj) = raw.as_object_mut() {
        obj.insert("pending_id".into(), json!(pid));
    }
    requests.queue.push_back(parked);
    let shown = matches!(*cur_mode, SessionMode::Approval | SessionMode::Question);
    if requests.queue.len() == 1 || !shown {
        surface_parked(store, session_id, cur_mode, &requests.queue[0]);
    }
}

/// The answer to an approval request:
/// - command and file-change approvals take a `{decision}`;
/// - `item/permissions/requestApproval` takes the GRANTED subset of the
///   requested profile (`{permissions, scope}`), so allowing grants exactly
///   what was asked for this turn and denying grants nothing;
/// - an MCP tool-call approval (an elicitation) takes an elicitation result:
///   `accept` with empty content is a plain "Allow" (codex's
///   `parse_mcp_tool_approval_elicitation_response`), `decline` a rejection.
///
/// `session` (the user picked the card's "Always allow" option, `/approve
/// {decision:"yes", alwaysOption}`) sends the session-scoped form of the
/// approve the request offers (see [`always_options`]). The legacy
/// `decision:"always"` is a plain approve and never reaches here as session:
/// - a command approval: `acceptForSession` when its `availableDecisions`
///   lists it (codex's own default list often does not — never the
///   persistent `acceptWithExecpolicyAmendment`, which writes a rule file);
/// - a file change: `acceptForSession` (always in its decision vocabulary);
/// - a permissions request: `scope:"session"`;
/// - an MCP tool call: `_meta:{persist:"session"}` when `_meta.persist`
///   offers `"session"` (codex 0.159 `mcp_tool_call.rs`, read as
///   `ReviewDecision::ApprovedForSession`) — never `"always"`, which
///   persists the approval into config.
fn approval_result(method: &str, params: &Value, approve: bool, session: bool) -> Value {
    let session = session && approve && session_grant(method, params).is_some();
    match method {
        "item/permissions/requestApproval" => {
            let mut granted = serde_json::Map::new();
            if approve {
                if let Some(requested) = params.get("permissions").and_then(Value::as_object) {
                    for (key, value) in requested {
                        if !value.is_null() {
                            granted.insert(key.clone(), value.clone());
                        }
                    }
                }
            }
            json!({ "permissions": granted, "scope": if session { "session" } else { "turn" } })
        }
        "mcpServer/elicitation/request" if approve => {
            let meta = if session {
                json!({ "persist": "session" })
            } else {
                Value::Null
            };
            json!({ "action": "accept", "content": {}, "_meta": meta })
        }
        "mcpServer/elicitation/request" => {
            json!({ "action": "decline", "content": null, "_meta": null })
        }
        _ => json!({ "decision": match (approve, session) {
            (true, true) => "acceptForSession",
            (true, false) => "accept",
            (false, _) => "decline",
        } }),
    }
}

/// The session-scoped grant this approval request offers, as
/// `(kind, label)` — `None` when it offers none (an "always" is then a plain
/// approve). `kind` is the wire decision it maps to.
fn session_grant(method: &str, params: &Value) -> Option<(&'static str, String)> {
    match method {
        "item/commandExecution/requestApproval" => params
            .get("availableDecisions")
            .and_then(Value::as_array)?
            .iter()
            .any(|d| d.as_str() == Some("acceptForSession"))
            .then(|| {
                (
                    "acceptForSession",
                    "Always allow this command for this session".to_string(),
                )
            }),
        // A request for write access under a root (`grantRoot`) says so: the
        // session grant then covers that whole root, not just these files.
        "item/fileChange/requestApproval" => Some((
            "acceptForSession",
            match params
                .get("grantRoot")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|r| !r.is_empty())
            {
                Some(root) => format!("Always allow writes under {root} for this session"),
                None => "Always allow changes to these files for this session".to_string(),
            },
        )),
        "item/permissions/requestApproval" => Some((
            "permissionsSession",
            "Grant these permissions for this session".to_string(),
        )),
        "mcpServer/elicitation/request" => {
            let persist = elicitation_body(params).pointer("/_meta/persist")?;
            let offered = match persist {
                Value::String(p) => p == "session",
                Value::Array(list) => list.iter().any(|p| p.as_str() == Some("session")),
                _ => false,
            };
            offered.then(|| {
                (
                    "mcpPersistSession",
                    "Always allow this tool for this session".to_string(),
                )
            })
        }
        _ => None,
    }
}

/// The card's `raw.always_options` (same shape as the Claude stream's):
/// `[{id, label, scope:"session", kind}]` — at most one entry for codex, id
/// `<pending_id>:0` — and empty when the request offers no session grant.
fn always_options(method: &str, params: &Value, pending_id: &str) -> Value {
    match session_grant(method, params) {
        Some((kind, label)) => json!([{
            "id": format!("{pending_id}:0"), "label": label, "scope": "session", "kind": kind
        }]),
        None => json!([]),
    }
}

/// The card id clients echo back (`requestId` on `/approve` and `/answer`):
/// the JSON-RPC request id as a string.
fn pending_id(id: &Value) -> String {
    id.as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| id.to_string())
}

/// Whether an answer naming `named` (a `pending_id`) may answer `head`.
fn names_head(named: Option<&str>, head: &ParkedRequest) -> bool {
    named.is_none_or(|n| n == pending_id(&head.id))
}

/// An `mcpServer/elicitation/request`'s request fields. The app-server
/// FLATTENS `McpServerElicitationRequest` into the params (`mode`, `message`,
/// `requestedSchema`, `url`, `_meta` sit beside `threadId`/`serverName` —
/// codex 0.159 `v2/mcp.rs`, `#[serde(flatten)]`, and its own serialization
/// test); a nested `request` object is accepted too, for safety.
fn elicitation_body(params: &Value) -> &Value {
    match params.get("request") {
        Some(body @ Value::Object(_)) => body,
        _ => params,
    }
}

/// Answer the FIFO head with the user's approval decision, then surface the
/// next parked request (parallel tool calls can park several) or release the
/// card. Answering the head (the request `surface_parked` displayed) is what
/// guarantees the user approves the card they actually saw; a decision while
/// a question is the head is dropped.
///
/// A decision naming another card (`request_id`), or an always option the
/// head does not offer, is dropped too — never applied to the wrong request.
///
/// Returns the message to steer into the turn, if any: codex's `decline`
/// carries no reason, so a deny with a note is followed by the note as an
/// ordinary user message — `Denied <tool>: <note>` — for the model to read.
fn resolve_approval(
    store: &SessionStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    requests: &mut ServerRequests,
    cur_mode: &mut SessionMode,
    decision: &ManagedDecision,
    turn_running: bool,
) -> Option<String> {
    let Some(
        head @ ParkedRequest {
            kind: ParkedKind::Approval { raw, .. },
            ..
        },
    ) = requests.queue.front()
    else {
        tracing::debug!(session = %session_id, "codex: decision with no parked approval at the head — dropped");
        return None;
    };
    if !names_head(decision.request_id.as_deref(), head) {
        tracing::debug!(session = %session_id, "codex: decision for a card that is not the head — dropped");
        return None;
    }
    let session = match &decision.always_option {
        None => false,
        Some(option) => {
            let offered = raw["always_options"].as_array().is_some_and(|o| {
                o.iter()
                    .any(|o| o.get("id").and_then(Value::as_str) == Some(option.as_str()))
            });
            if !offered {
                tracing::debug!(session = %session_id, "codex: always option the head does not offer — dropped");
                return None;
            }
            true
        }
    };
    let Some(ParkedRequest {
        id,
        kind:
            ParkedKind::Approval {
                method,
                raw,
                tool,
                summary,
            },
        ..
    }) = requests.queue.pop_front()
    else {
        return None;
    };
    let result = approval_result(&method, &raw, decision.approve, session);
    let _ = out_tx.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    surface_next(store, session_id, requests, cur_mode, turn_running);
    let note = decision
        .note
        .clone()
        .filter(|_| !decision.approve)
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty())?;
    let what = tool
        .or(summary)
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "that request".into());
    Some(format!("Denied {what}: {note}"))
}

/// Answer the parked `item/tool/requestUserInput` (or form/url elicitation)
/// at the FIFO head with the user's choices, then surface the next request.
/// An answer while an approval is the head is dropped (the user cannot have
/// been answering it). Returns a notice to show when an elicitation answer
/// did not fit its schema and was declined instead.
fn resolve_question(
    store: &SessionStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    requests: &mut ServerRequests,
    cur_mode: &mut SessionMode,
    answer: &ManagedAnswer,
    turn_running: bool,
) -> Option<String> {
    let Some(
        head @ ParkedRequest {
            kind: ParkedKind::Question { .. } | ParkedKind::Form { .. },
            ..
        },
    ) = requests.queue.front()
    else {
        tracing::debug!(session = %session_id, "codex: answer with no parked question at the head — dropped");
        return None;
    };
    if !names_head(answer.request_id.as_deref(), head) {
        tracing::debug!(session = %session_id, "codex: answer for a card that is not the head — dropped");
        return None;
    }
    let ParkedRequest { id, kind, .. } = requests.queue.pop_front()?;
    // The answers themselves are never logged: a question may be `isSecret`.
    let (result, invalid) = match kind {
        ParkedKind::Question { wire, .. } => (user_input_response(&wire, answer), None),
        ParkedKind::Form { form, .. } => {
            let reply = elicitation::reply(&form, answer);
            // Codex's `McpServerElicitationRequestResponse` spells every
            // field out: `content: null` when there is none (Claude reads a
            // null as malformed, so the shared body omits it).
            let mut result = reply.result();
            if result.get("content").is_none() {
                result["content"] = Value::Null;
            }
            result["_meta"] = Value::Null;
            let invalid = match reply {
                ElicitationReply::Invalid(why) => Some(why),
                _ => None,
            };
            (result, invalid)
        }
        ParkedKind::Approval { .. } => return None,
    };
    let _ = out_tx.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    surface_next(store, session_id, requests, cur_mode, turn_running);
    invalid.map(|why| {
        format!("⚠️ The answer couldn't be sent to the MCP server ({why}), so its request was declined.")
    })
}

/// Answer every non-blocking question whose wait is over with no answers
/// (`{answers: {}}`), clearing its card — codex's TUI auto-resolves them the
/// same way, so the model is never left waiting on a question the user did
/// not have to answer.
fn expire_parked(
    store: &SessionStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    requests: &mut ServerRequests,
    cur_mode: &mut SessionMode,
    now: std::time::Instant,
    turn_running: bool,
) {
    let expired = |r: &ParkedRequest| r.deadline.is_some_and(|d| d <= now);
    if !requests.queue.iter().any(expired) {
        return;
    }
    let head_expired = requests.queue.front().is_some_and(expired);
    requests.queue.retain(|r| {
        if !expired(r) {
            return true;
        }
        tracing::debug!(session = %session_id, request = %r.id, "codex: non-blocking question timed out — answered empty");
        let _ = out_tx.send(json!({ "jsonrpc": "2.0", "id": r.id, "result": { "answers": {} } }));
        false
    });
    if head_expired {
        surface_next(store, session_id, requests, cur_mode, turn_running);
    }
}

/// Drop parked requests the server has voided, re-surfacing the head when it
/// was among them. `serverRequest/resolved` names one request (answered —
/// possibly in the hybrid TUI — or cleared by a turn start/complete/interrupt).
fn drop_parked(
    store: &SessionStore,
    session_id: &str,
    requests: &mut ServerRequests,
    cur_mode: &mut SessionMode,
    turn_running: bool,
    void: impl Fn(&ParkedRequest) -> bool,
) {
    let head_voided = requests.queue.front().is_some_and(&void);
    let before = requests.queue.len();
    requests.queue.retain(|r| !void(r));
    if requests.queue.len() != before {
        tracing::debug!(session = %session_id, dropped = before - requests.queue.len(), "codex: server cleared parked requests");
    }
    if head_voided {
        surface_next(store, session_id, requests, cur_mode, turn_running);
    }
}

/// Codex's free-text encoding, matching its own TUI picker: a typed answer
/// rides as a `user_note: …` entry, behind "None of the above" when the
/// question offers that choice (`isOther`).
const USER_NOTE_PREFIX: &str = "user_note: ";
const OTHER_OPTION_LABEL: &str = "None of the above";

/// Build the `item/tool/requestUserInput` response —
/// `{answers: {<questionId>: {answers: [..]}}}` — from the `/answer` payload,
/// which carries one entry per question in display order (or a lone
/// `option`/`text` for the first). An option number or an exact option label
/// becomes that label; anything else is free text, encoded the way Codex's
/// own picker encodes it. An unanswered question gets an empty list.
fn user_input_response(questions: &[Value], answer: &ManagedAnswer) -> Value {
    let mut answers = serde_json::Map::new();
    for (i, q) in questions.iter().enumerate() {
        let Some(qid) = q.get("id").and_then(Value::as_str) else {
            continue;
        };
        let raw = match &answer.answers {
            Some(list) => list.get(i).cloned(),
            None if i == 0 => answer
                .option
                .map(|o| o.to_string())
                .or_else(|| answer.text.clone()),
            None => None,
        };
        // A `"text"` kind is literal: "3" typed by the user is not option 3.
        let literal = answer
            .answer_kinds
            .as_ref()
            .and_then(|k| k.get(i))
            .is_some_and(|k| k == "text");
        let labels: Vec<&str> = q
            .get("options")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|o| o.get("label").and_then(Value::as_str))
            .collect();
        let chosen = raw.map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
        let list: Vec<String> = match chosen {
            None => Vec::new(),
            Some(r) => {
                let by_number = (!literal)
                    .then(|| r.parse::<usize>().ok())
                    .flatten()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|n| labels.get(n).copied());
                match by_number.or_else(|| labels.iter().copied().find(|l| *l == r)) {
                    Some(label) => vec![label.to_string()],
                    None => {
                        let is_other = q.get("isOther").and_then(Value::as_bool) == Some(true);
                        let mut list = Vec::new();
                        if is_other && !labels.is_empty() {
                            list.push(OTHER_OPTION_LABEL.to_string());
                        }
                        list.push(format!("{USER_NOTE_PREFIX}{r}"));
                        list
                    }
                }
            }
        };
        answers.insert(qid.to_string(), json!({ "answers": list }));
    }
    json!({ "answers": answers })
}

/// Codex's `ToolRequestUserInputQuestion`s as the card Claude's AskUserQuestion
/// parks. Codex questions are single-choice; `header` is its short label.
fn user_input_card(questions: &[Value]) -> Vec<PendingQuestion> {
    questions
        .iter()
        .map(|q| {
            let text = |k: &str| q.get(k).and_then(Value::as_str).map(str::trim);
            let header = text("header").filter(|h| !h.is_empty()).map(str::to_owned);
            PendingQuestion {
                question: text("question")
                    .filter(|t| !t.is_empty())
                    .map(str::to_owned)
                    .or_else(|| header.clone())
                    .unwrap_or_default(),
                header,
                multi_select: false,
                options: q
                    .get("options")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|o| {
                        Some(PendingOption {
                            label: o.get("label").and_then(Value::as_str)?.to_string(),
                            description: o
                                .get("description")
                                .and_then(Value::as_str)
                                .filter(|d| !d.is_empty())
                                .map(str::to_owned),
                        })
                    })
                    .collect(),
                secret: q.get("isSecret").and_then(Value::as_bool) == Some(true),
                elicitation: None,
            }
        })
        .collect()
}

/// JSON-RPC "method not found", the answer to every server request this
/// client does not implement — so the agent is told at once instead of
/// blocking on a reply that never comes.
const METHOD_NOT_FOUND: i64 = -32601;

/// `_meta.codex_approval_kind` on an elicitation that is really codex asking
/// to run an MCP tool (`core/src/mcp_tool_call.rs`). With codex 0.159's
/// default-on `tool_call_mcp_elicitation` feature, EVERY approval of an MCP
/// tool without `readOnlyHint` — our own workspacer facade and AskUserQuestion
/// tools included — arrives this way, not as a `requestApproval`.
const MCP_TOOL_CALL_APPROVAL_KIND: &str = "mcp_tool_call";

/// The approval card for an MCP tool-call elicitation: the server (and the
/// tool's title when codex supplied one) as the tool, codex's own rendered
/// question as the summary.
fn mcp_tool_approval_card(params: &Value) -> (Option<String>, Option<String>, Value) {
    let server = params
        .get("serverName")
        .and_then(Value::as_str)
        .unwrap_or("mcp");
    let body = elicitation_body(params);
    let title = body
        .pointer("/_meta/tool_title")
        .and_then(Value::as_str)
        .filter(|t| !t.trim().is_empty());
    let tool = match title {
        Some(title) => format!("{server}: {title}"),
        None => format!("mcp {server}"),
    };
    let summary = body
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_owned);
    (Some(tool), summary, params.clone())
}

/// Answer — or deliberately leave — a server→client request (it carries an
/// `id`).
///
/// HEADLESS answers every one: approvals and questions once the user decides,
/// the rest immediately, so no request can leave the turn hanging.
///
/// HYBRID shares the thread with codex's own TUI, and codex sends a thread's
/// requests to EVERY subscribed connection, taking the first reply
/// (`outgoing_message.rs send_request_to_connections`). There an immediate
/// refusal from us would pre-empt a TUI that can actually handle the request,
/// so anything we cannot show is left for the TUI. Parking is never a reply,
/// so approvals and questions still park on both surfaces; whichever answers
/// first wins, and `serverRequest/resolved` clears the other's card.
#[allow(clippy::too_many_arguments)]
fn handle_server_request(
    value: &Value,
    method: &str,
    params: &Value,
    approval_card: Option<(Option<String>, Option<String>, Value)>,
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    policy: &TurnPolicy,
    requests: &mut ServerRequests,
    headless: bool,
) {
    let id = value.get("id").cloned().unwrap_or(Value::Null);
    let text = |k: &str| params.get(k).and_then(Value::as_str).map(str::to_owned);
    let (thread_id, turn_id) = (text("threadId"), text("turnId"));
    let mcp_tool_approval = method == "mcpServer/elicitation/request"
        && elicitation_body(params)
            .pointer("/_meta/codex_approval_kind")
            .and_then(Value::as_str)
            == Some(MCP_TOOL_CALL_APPROVAL_KIND);
    match method {
        // YOLO accepts inline; otherwise park the request id + card and
        // surface the FIFO head, so the user's /approve decision answers the
        // request that's actually on screen (see `resolve_approval`, called
        // from the decision branch in run_session).
        m if m.ends_with("/requestApproval") || mcp_tool_approval => {
            if policy.bypassing() {
                let result = approval_result(method, params, true, false);
                let _ = out_tx.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
                return;
            }
            let (tool, summary, mut raw) = if mcp_tool_approval {
                mcp_tool_approval_card(params)
            } else {
                approval_card.unwrap_or((None, None, params.clone()))
            };
            if let Some(obj) = raw.as_object_mut() {
                obj.insert(
                    "always_options".into(),
                    always_options(method, params, &pending_id(&id)),
                );
            }
            park_request(
                store,
                session_id,
                requests,
                cur_mode,
                ParkedRequest {
                    id,
                    thread_id,
                    turn_id,
                    deadline: None,
                    kind: ParkedKind::Approval {
                        method: method.to_string(),
                        tool,
                        summary,
                        raw,
                    },
                },
            );
        }
        // A question for the human — parked even under YOLO, like Claude's
        // AskUserQuestion: auto-answering it would be nonsense. A non-blocking
        // one is answered empty if the user lets it lapse.
        "item/tool/requestUserInput" => {
            let wire = params
                .get("questions")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if wire.is_empty() {
                if headless {
                    let _ = out_tx
                        .send(json!({ "jsonrpc": "2.0", "id": id, "result": { "answers": {} } }));
                }
                return;
            }
            // codex reads a missing `isBlocking` as blocking.
            let blocking = params.get("isBlocking").and_then(Value::as_bool) != Some(false);
            park_request(
                store,
                session_id,
                requests,
                cur_mode,
                ParkedRequest {
                    id,
                    thread_id,
                    turn_id,
                    deadline: (!blocking)
                        .then(|| std::time::Instant::now() + NON_BLOCKING_QUESTION_TIMEOUT),
                    kind: ParkedKind::Question {
                        card: user_input_card(&wire),
                        wire,
                        raw: params.clone(),
                    },
                },
            );
        }
        // Any other elicitation: a form (flat primitive schema) or url request
        // parks on the question card — under YOLO too, since it asks for the
        // user's data, not permission. Anything the card cannot express:
        // headless declines at once (the MCP call fails cleanly instead of
        // hanging the turn); hybrid leaves it to the TUI. Either way the
        // conversation says so.
        "mcpServer/elicitation/request" => {
            let server = params
                .get("serverName")
                .and_then(Value::as_str)
                .unwrap_or("an MCP server");
            let body = elicitation_body(params);
            let message = body.get("message").and_then(Value::as_str).unwrap_or("");
            let card = match body.get("mode").and_then(Value::as_str) {
                Some("url") => elicitation::url_card(
                    server,
                    message,
                    body.get("url").and_then(Value::as_str).unwrap_or(""),
                ),
                None | Some("form") => elicitation::form_card(
                    server,
                    message,
                    body.get("requestedSchema").unwrap_or(&Value::Null),
                    None,
                ),
                Some(other) => Err(FormError::Unsupported(format!("mode `{other}`"))),
            };
            if let Ok((form, card)) = card {
                park_request(
                    store,
                    session_id,
                    requests,
                    cur_mode,
                    ParkedRequest {
                        id,
                        thread_id,
                        turn_id,
                        deadline: None,
                        kind: ParkedKind::Form {
                            form,
                            card,
                            raw: params.clone(),
                        },
                    },
                );
                return;
            }
            let asked = body
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(|m| format!(" It asked: “{m}”"))
                .unwrap_or_default();
            let notice = if headless {
                tracing::warn!(session = %session_id, server = %server, "codex: MCP elicitation declined — no UI for it yet");
                let _ = out_tx.send(json!({
                    "jsonrpc": "2.0", "id": id,
                    "result": { "action": "decline", "content": null, "_meta": null }
                }));
                format!("⚠️ The MCP server `{server}` asked for input, which Workspacer cannot show yet, so the request was declined.{asked}")
            } else {
                tracing::info!(session = %session_id, server = %server, "codex: MCP elicitation left for the TUI");
                format!("⚠️ The MCP server `{server}` asked for input, which Workspacer cannot show yet — answer it in the Terminal view.{asked}")
            };
            apply_updates(
                store,
                conv,
                session_id,
                vec![AgentUpdate::Notice(notice)],
                cur_mode,
                acc,
            );
        }
        _ => {
            let first = requests.unsupported_logged.insert(method.to_string());
            if !headless {
                if first {
                    tracing::info!(session = %session_id, method = %method, "codex: unsupported server request left for the TUI");
                }
                return;
            }
            if first {
                tracing::warn!(session = %session_id, method = %method, "codex: unsupported server request — answered with method-not-found");
            }
            let _ = out_tx.send(json!({
                "jsonrpc": "2.0", "id": id,
                "error": { "code": METHOD_NOT_FOUND, "message": format!("workspacer does not support {method}") }
            }));
        }
    }
}

// ── Model listing ────────────────────────────────────────────────────────────

/// List the models Codex offers (cached; see [`super::cached_or_fetch`]).
pub async fn list_models(bin: &str, cwd: &str) -> anyhow::Result<Vec<ModelInfo>> {
    let (owned_bin, owned_cwd) = (bin.to_owned(), cwd.to_owned());
    super::cached_or_refresh(format!("codex:{bin}"), async move {
        fetch_models(&owned_bin, &owned_cwd).await
    })
    .await
}

/// Live query: boot a throwaway `codex app-server`, `initialize`, ask for the
/// catalog via `model/list`, then drop the process. Hidden models are skipped;
/// the rest map to the picker with their `displayName` as label, the
/// server-flagged default marked, and that model's supported reasoning-effort
/// ids preserved. The latter is intentionally live metadata: Codex effort
/// ladders vary by model and evolve with the installed CLI.
async fn fetch_models(bin: &str, cwd: &str) -> anyhow::Result<Vec<ModelInfo>> {
    let mut child = Command::new(bin)
        .arg("app-server")
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .scrub_host_authority()
        .no_console_window()
        .spawn()
        .with_context(|| format!("spawning `{bin} app-server`"))?;

    let mut stdin = child.stdin.take().context("codex app-server: no stdin")?;
    let stdout = child.stdout.take().context("codex app-server: no stdout")?;
    let mut lines = BufReader::new(stdout).lines();

    write_msg(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "clientInfo": { "name": "workspacer", "version": "0.1" } }
        }),
    )
    .await?;
    write_msg(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "model/list", "params": {} }),
    )
    .await?;

    // Read until the response to id=2 arrives (or stdout closes). A short overall
    // timeout keeps a wedged binary from hanging the picker.
    let read = async {
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("id").and_then(Value::as_u64) != Some(2) {
                continue;
            }
            let data = value
                .get("result")
                .and_then(|r| r.get("data"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let models = data
                .iter()
                .filter(|m| !m.get("hidden").and_then(Value::as_bool).unwrap_or(false))
                .filter_map(model_info_from_value)
                .collect::<Vec<_>>();
            return Ok(models);
        }
        anyhow::bail!("codex app-server closed before answering model/list");
    };

    let result = tokio::time::timeout(std::time::Duration::from_secs(10), read)
        .await
        .context("timed out listing codex models")?;
    let _ = child.kill().await;
    let mut models = result?;
    // Optional metadata must not hold an otherwise complete catalog hostage.
    // Dropping the timed-out output future also kills its probe process.
    if let Ok(Ok(output)) = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        Command::new(bin)
            .args(["debug", "models", "--bundled"])
            .current_dir(cwd)
            .kill_on_drop(true)
            .scrub_host_authority()
            .no_console_window()
            .output(),
    )
    .await
    {
        if output.status.success() {
            if let Ok(raw) = serde_json::from_slice::<Value>(&output.stdout) {
                for row in raw
                    .get("models")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let Some(id) = row.get("slug").and_then(Value::as_str) else {
                        continue;
                    };
                    let Some(model) = models.iter_mut().find(|model| model.id == id) else {
                        continue;
                    };
                    model.default_context_window =
                        row.get("context_window").and_then(Value::as_u64);
                    model.max_context_window =
                        row.get("max_context_window").and_then(Value::as_u64);
                    model.effective_context_window_percent = row
                        .get("effective_context_window_percent")
                        .and_then(Value::as_u64);
                }
            }
        }
    }
    Ok(models)
}

/// Parse one Codex app-server `model/list` row. Kept separate from the process
/// handshake so the model-specific effort contract is easy to regression-test.
fn model_info_from_value(model: &Value) -> Option<ModelInfo> {
    let id = model
        .get("model")
        .or_else(|| model.get("id"))
        .and_then(Value::as_str)?
        .to_string();
    let label = model
        .get("displayName")
        .and_then(Value::as_str)
        .unwrap_or(&id)
        .to_string();
    let default = model
        .get("isDefault")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let effort_levels = model
        .get("supportedReasoningEfforts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|effort| {
            effort
                .get("reasoningEffort")
                .or_else(|| effort.get("reasoning_effort"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    // The level a turn runs at when no `-c model_reasoning_effort=` is passed.
    // Per model, and it genuinely varies (verified against the installed CLI:
    // 'medium' for gpt-5.6-sol, 'xhigh' for gpt-5.5), so it can't be a constant.
    let default_effort = model
        .get("defaultReasoningEffort")
        .or_else(|| model.get("default_reasoning_effort"))
        .and_then(Value::as_str)
        .map(str::to_string);
    Some(ModelInfo {
        id,
        label,
        default,
        effort_levels,
        default_effort,
        default_context_window: None,
        max_context_window: None,
        effective_context_window_percent: None,
    })
}

// ── Live client ─────────────────────────────────────────────────────────────

/// Fixed vocabulary only: lifecycle records never include protocol payloads,
/// command arguments, error strings, prompts, or facade credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DriverExit {
    ReservePortFailed,
    SpawnFailed,
    ReadinessFailed,
    ConnectFailed,
    WebsocketClose,
    WebsocketEof,
    WebsocketReadFailed,
    WebsocketWriteFailed,
    WriterTaskFailed,
    OutboundClosed,
    InputClosed,
    DecisionClosed,
    InterruptClosed,
    ModelClosed,
    ChildExited,
    ChildWaitFailed,
    DiscoveryExpired,
    TuiExited,
    FallbackSpawnFailed,
    Superseded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CleanupOutcome {
    NotSpawned,
    Pending,
    GroupGone,
    GroupStillPresent,
    SignalFailed,
    ReapFailed,
    ReapTimedOut,
    // The job could not be terminated, so only the direct child was killed.
    // Never describe a direct-child reap as tree success.
    #[cfg(not(unix))]
    DirectChildOnly,
}

impl CleanupOutcome {
    fn failed(self) -> bool {
        matches!(
            self,
            Self::GroupStillPresent | Self::SignalFailed | Self::ReapFailed | Self::ReapTimedOut
        )
    }
}

/// Owns precisely one app-server attempt. No lookup by session id, cwd, or
/// provider name. A superseded driver still cleans THIS handle, never its heir.
struct OwnedAppServer {
    child: tokio::process::Child,
    pid: u32,
    session: String,
    generation: u64,
    // Once signaling is finished, Drop must never signal the numeric group
    // again: wait() may have released its PID for reuse.
    signal_pending: bool,
    cleanup: Option<CleanupOutcome>,
    exit_status: Option<std::process::ExitStatus>,
    /// Kills the server with the app if the app dies without cleaning up; on
    /// Windows, also how cleanup reaches the server's own children.
    #[cfg_attr(unix, allow(dead_code))]
    tie: crate::tied_child::Tie,
    #[cfg(not(unix))]
    tree_signaled: bool,
}

impl OwnedAppServer {
    fn spawn(cmd: &mut Command, evidence: &DriverEvidence) -> std::io::Result<Self> {
        #[cfg(unix)]
        cmd.process_group(0);
        let (child, tie) = crate::tied_child::spawn(
            cmd.kill_on_drop(true)
                .scrub_host_authority()
                .no_console_window(),
        )?;
        let pid = child.id().expect("newly spawned app-server has a PID");
        Ok(Self {
            child,
            pid,
            session: evidence.session.clone(),
            generation: evidence.generation,
            signal_pending: true,
            cleanup: None,
            exit_status: None,
            tie,
            #[cfg(not(unix))]
            tree_signaled: false,
        })
    }

    /// Observe exit WITHOUT reaping on Unix. The unreaped direct child pins
    /// the group identity even when the server exits before its descendants.
    fn has_exited(&mut self) -> std::io::Result<bool> {
        #[cfg(unix)]
        {
            use nix::libc;
            let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
            let result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    self.pid as libc::id_t,
                    info.as_mut_ptr(),
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if result != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(unsafe { info.assume_init().si_pid() } != 0)
        }
        #[cfg(not(unix))]
        {
            self.child.try_wait().map(|status| status.is_some())
        }
    }

    async fn exited(&mut self) -> std::io::Result<()> {
        loop {
            if self.has_exited()? {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    fn signal_owned(&mut self) -> std::io::Result<()> {
        if !self.signal_pending {
            return Ok(());
        }
        self.signal_pending = false;
        #[cfg(unix)]
        {
            // Refuse a numeric group signal if something outside this owner
            // reaped the anchor. WNOWAIT above is essential to this contract.
            self.has_exited()?;
            use nix::{
                errno::Errno,
                sys::signal::{killpg, Signal},
                unistd::Pid,
            };
            match killpg(Pid::from_raw(self.pid as i32), Signal::SIGKILL) {
                Ok(()) | Err(Errno::ESRCH) => Ok(()),
                Err(err) => Err(std::io::Error::from_raw_os_error(err as i32)),
            }
        }
        #[cfg(not(unix))]
        {
            match self.tie.terminate() {
                Ok(()) => {
                    self.tree_signaled = true;
                    Ok(())
                }
                Err(_) => self.child.start_kill(),
            }
        }
    }

    async fn cleanup(&mut self) -> CleanupOutcome {
        if let Some(outcome) = self.cleanup {
            return outcome;
        }
        let signaled = self.signal_owned().is_ok();
        let reaped =
            tokio::time::timeout(std::time::Duration::from_secs(2), self.child.wait()).await;
        if let Ok(Ok(status)) = &reaped {
            self.exit_status = Some(*status);
        }
        let outcome = match reaped {
            Err(_) => CleanupOutcome::ReapTimedOut,
            Ok(Err(_)) => CleanupOutcome::ReapFailed,
            Ok(Ok(_)) if !signaled => CleanupOutcome::SignalFailed,
            Ok(Ok(_)) => {
                #[cfg(unix)]
                {
                    use nix::{errno::Errno, sys::signal::killpg, unistd::Pid};
                    // Probe only after reap. Never send another signal to a
                    // numeric PGID whose anchor has been released.
                    let gone = async {
                        loop {
                            match killpg(Pid::from_raw(self.pid as i32), None) {
                                Err(Errno::ESRCH) => return true,
                                Err(_) => return false,
                                Ok(()) => {
                                    tokio::time::sleep(std::time::Duration::from_millis(20)).await
                                }
                            }
                        }
                    };
                    if tokio::time::timeout(std::time::Duration::from_secs(2), gone).await
                        == Ok(true)
                    {
                        CleanupOutcome::GroupGone
                    } else {
                        CleanupOutcome::GroupStillPresent
                    }
                }
                #[cfg(not(unix))]
                {
                    if self.tree_signaled {
                        CleanupOutcome::GroupGone
                    } else {
                        CleanupOutcome::DirectChildOnly
                    }
                }
            }
        };
        self.cleanup = Some(outcome);
        outcome
    }
}

impl Drop for OwnedAppServer {
    fn drop(&mut self) {
        if self.cleanup.is_none() {
            let signaled = self.signal_owned().is_ok();
            // Cancellation/panic is only best effort: no async wait is possible
            // in Drop. Do not call it verified cleanup.
            tracing::warn!(session = %self.session, generation = self.generation, appserver_pid = self.pid, signaled,
                "codex app-server owner dropped without verified cleanup");
        }
    }
}

pub(super) struct DriverEvidence {
    session: String,
    generation: u64,
    pid: Option<u32>,
    reason: DriverExit,
    cleanup: CleanupOutcome,
    exit_status: Option<std::process::ExitStatus>,
    #[cfg(test)]
    records: Vec<&'static str>,
    #[cfg(test)]
    registration_hook: Option<Box<dyn FnOnce() + Send>>,
}

impl DriverEvidence {
    pub(super) fn new(session: &str, generation: u64) -> Self {
        Self {
            session: session.to_owned(),
            generation,
            pid: None,
            reason: DriverExit::ReservePortFailed,
            cleanup: CleanupOutcome::NotSpawned,
            exit_status: None,
            #[cfg(test)]
            records: Vec::new(),
            #[cfg(test)]
            registration_hook: None,
        }
    }

    #[cfg(test)]
    fn before_registration(&mut self) {
        if let Some(hook) = self.registration_hook.take() {
            hook();
        }
    }

    // One record per attempt/terminal boundary, independent of turn count.
    fn record(&mut self, event: &'static str) {
        #[cfg(test)]
        self.records.push(event);
        if !matches!(
            self.cleanup,
            CleanupOutcome::NotSpawned | CleanupOutcome::Pending | CleanupOutcome::GroupGone
        ) {
            tracing::warn!(session = %self.session, generation = self.generation,
                appserver_pid = ?self.pid, cleanup = ?self.cleanup, event,
                "codex process-tree cleanup not verified");
        }
        let terminal_reason = (event != "appserver_started").then_some(self.reason);
        tracing::info!(session = %self.session, generation = self.generation,
            appserver_pid = ?self.pid, reason = ?terminal_reason, exit_status = ?self.exit_status,
            cleanup = ?self.cleanup, process_group = ?self.pid.filter(|_| cfg!(unix)), event, "codex lifecycle");
    }
}

async fn write_rpc<S>(mut sink: S, mut rx: mpsc::UnboundedReceiver<Value>) -> DriverExit
where
    S: futures_util::Sink<Message> + Unpin,
{
    while let Some(value) = rx.recv().await {
        if sink.send(Message::Text(value.to_string())).await.is_err() {
            return DriverExit::WebsocketWriteFailed;
        }
    }
    DriverExit::OutboundClosed
}

/// Spawn and drive a Codex-managed session in the background. Returns
/// immediately; the session id is already registered in `store` by the caller.
#[allow(clippy::too_many_arguments)]
pub fn spawn_session(
    store: SessionStore,
    conv: ConversationStore,
    session_id: String,
    generation: u64,
    cwd: String,
    model: Option<String>,
    effort: Option<String>,
    context_window: Option<u64>,
    bin: String,
    yolo: bool,
    headless: bool,
    resume_thread: Option<String>,
    fork: Option<CodexFork>,
    facade: Facade,
    // The profile's CODEX_HOME and its extra argv (`codex -p <preset>`).
    // Carried, not interpreted: the daemon does not decide what a Codex
    // profile means, it only stops dropping it. See `SpawnExtras`.
    extras: SpawnExtras,
) {
    // The caller claimed this token atomically with managed row publication.
    tokio::spawn(async move {
        let mut evidence = DriverEvidence::new(&session_id, generation);
        let result = run_session(
            &store,
            &conv,
            &session_id,
            &cwd,
            model,
            effort,
            context_window,
            &bin,
            yolo,
            headless,
            resume_thread,
            fork,
            &facade,
            &extras,
            &mut evidence,
        )
        .await;
        if result.is_err() {
            tracing::warn!(session = %session_id, generation, reason = ?evidence.reason,
                cleanup = ?evidence.cleanup, "codex managed session ended with error");
        }
        // Both drops belong to this lifetime or to neither. Forgetting the
        // conversation unconditionally was the hole left beside the guarded
        // teardown: for a driver-fed provider there is no transcript to rebuild
        // from, so a superseded exit erased the successor's visible history for
        // good.
        finish_driver(&store, &conv, &mut evidence);
    });
}

fn finish_driver(store: &SessionStore, conv: &ConversationStore, evidence: &mut DriverEvidence) {
    let _ = store.deregister_managed_with(&evidence.session, evidence.generation, || {
        conv.forget(&evidence.session);
    });
    evidence.record("driver_terminal");
}

/// Shown in the conversation when a codex session degrades to the rollout
/// fallback, so the degradation is legible to whoever dispatched it rather than
/// being inferred from a missing structured result.
const DEGRADED_NOTICE: &str = "⚠️ Codex degraded to the rollout fallback: the \
app-server RPC path was unavailable, so this session runs as a terminal UI with \
its transcript tailed into the GUI. Workspacer MCP tools and role instructions \
are still attached; approvals happen in the Term view, and text arrives in \
transcript-sized chunks rather than token deltas.";

/// The same degradation, but for a session that was asked for HEADLESS. It says
/// the extra thing that matters there: a Term view now exists where the caller
/// was promised none, so approvals have somewhere to go — and on a client with
/// no terminal surface (mobile, the web app) they do not.
const DEGRADED_FROM_HEADLESS_NOTICE: &str = "⚠️ Codex could not start its \
app-server, so this HEADLESS session degraded to the rollout fallback: a \
terminal UI with its transcript tailed into the GUI. A Term view has appeared \
on this pane — approvals happen there, not as structured cards, and clients \
with no terminal (mobile, web) cannot answer them. Workspacer MCP tools and \
role instructions are still attached. Check that `codex app-server` runs in \
this directory.";

/// The `-c mcp_servers.*` config overrides that attach the facade to a codex
/// process: the workspacer MCP facade (tools at the session's tier, token on the
/// URL) and the daemon's per-session AskUserQuestion shim.
///
/// ONE list, shared by the app-server and the fallback TUI. They took different
/// paths before, which is how the fallback silently came up with no tools at
/// all — a divergence that could only be noticed by its absence.
fn facade_mcp_overrides(session_id: &str, facade: &Facade) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(mcp_url) = &facade.mcp_url {
        out.push((
            "mcp_servers.workspacer.url".to_string(),
            Value::String(mcp_url.clone()).to_string(),
        ));
    }
    // AskUserQuestion: the daemon serves a per-session MCP endpoint that parks a
    // structured question for the GUI and blocks until /answer resolves it —
    // Codex's stand-in for Claude's native tool. The generous tool timeout is
    // the point: a question can legitimately wait on the user for hours.
    if let Some(api_base) = crate::daemon::API_BASE.get() {
        out.push((
            "mcp_servers.workspacer_ask.url".to_string(),
            Value::String(format!("{api_base}/mcp/ask/{session_id}")).to_string(),
        ));
        out.push((
            "mcp_servers.workspacer_ask.tool_timeout_sec".to_string(),
            "21600".to_string(),
        ));
    }
    out
}

/// A connected JSON-RPC-over-WebSocket stream to a session's `codex app-server`.
type CodexWs =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Start `codex app-server --listen ws://…` for this session on a free loopback
/// port and connect the ws client. Returns the child, the ws stream, and the ws
/// URL (the TUI attaches to it via `--remote`). An error means the ws path is
/// unavailable for this Codex build — the caller falls back to the rollout hybrid.
async fn start_appserver(
    session_id: &str,
    cwd: &str,
    bin: &str,
    facade: &Facade,
    // Headless only: (model, effort) config overrides. The app-server is the
    // thread's creator there, so what hybrid mode sets on the TUI process goes
    // on the server instead. `None` in hybrid mode — the TUI owns the config.
    overrides: Option<(Option<String>, Option<String>, Option<u64>)>,
    extras: &SpawnExtras,
    evidence: &mut DriverEvidence,
) -> anyhow::Result<(OwnedAppServer, CodexWs, String)> {
    let startup_started = std::time::Instant::now();
    // Each managed session gets its own app-server, so threads/approvals are
    // isolated per pane.
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")
            .context("reserving a port for codex app-server")?;
        listener.local_addr()?.port()
    };
    let ws_url = format!("ws://127.0.0.1:{port}");
    let http_base = format!("http://127.0.0.1:{port}");

    let mut cmd = Command::new(bin);
    cmd.arg("app-server").arg("--listen").arg(&ws_url);
    if let Some((model, effort, context_window)) = overrides {
        cmd.args(codex_override_args(
            model.as_deref(),
            effort.as_deref(),
            context_window,
        ));
    }
    // The workspacer MCP facade + the daemon's AskUserQuestion shim.
    for (key, value) in facade_mcp_overrides(session_id, facade) {
        cmd.arg("-c").arg(format!("{key}={value}"));
    }
    // The profile's own argv, LAST, so a preset can override what we set above.
    cmd.args(&extras.extra_args);
    // …and its config root. `envs` MERGES onto the inherited environment rather
    // than replacing it, which is what a profile means: read your config from
    // here, keep everything else.
    cmd.envs(&extras.env);
    evidence.reason = DriverExit::SpawnFailed;
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child =
        OwnedAppServer::spawn(&mut cmd, evidence).context("spawning codex app-server")?;
    evidence.pid = Some(child.pid);
    evidence.cleanup = CleanupOutcome::Pending;
    evidence.record("appserver_started");
    tracing::info!(session = %session_id, provider = "codex", stage = "appserver_spawned",
        elapsed_ms = startup_started.elapsed().as_millis() as u64, "spawn-timing");
    evidence.reason = DriverExit::ReadinessFailed;
    let connect = async {
        tokio::time::timeout(std::time::Duration::from_secs(10), wait_ready(&http_base))
            .await
            .context("codex readiness timeout")??;
        tracing::info!(session = %session_id, provider = "codex", stage = "appserver_ready",
            elapsed_ms = startup_started.elapsed().as_millis() as u64, "spawn-timing");
        evidence.reason = DriverExit::ConnectFailed;
        let (ws, _) =
            tokio::time::timeout(std::time::Duration::from_secs(5), connect_async(&ws_url))
                .await
                .context("codex websocket connect timeout")??;
        tracing::info!(session = %session_id, provider = "codex", stage = "appserver_connected",
            elapsed_ms = startup_started.elapsed().as_millis() as u64, "spawn-timing");
        Ok::<_, anyhow::Error>(ws)
    };
    let result = tokio::select! {
        result = connect => result,
        status = child.exited() => {
            evidence.reason = if status.is_ok() { DriverExit::ChildExited } else { DriverExit::ChildWaitFailed };
            Err(anyhow::anyhow!("codex app-server exited during startup"))
        }
    };
    match result {
        Ok(ws) => Ok((child, ws, ws_url)),
        Err(err) => {
            tracing::info!(session = %session_id, provider = "codex", stage = "appserver_startup",
                elapsed_ms = startup_started.elapsed().as_millis() as u64, outcome = "error", "spawn-timing");
            evidence.cleanup = child.cleanup().await;
            evidence.exit_status = child.exit_status;
            Err(err)
        }
    }
}

/// Fallback when the app-server ws path is unavailable: run the plain `codex` TUI
/// in a PTY (the Term view) and tail its rollout transcript for the GUI — the
/// same mechanism used on Windows. Less rich than the RPC path (approvals happen
/// in the Term; text lands in rollout-sized chunks rather than token deltas) but
/// robust and version-independent, so a Codex CLI that changed `app-server` /
/// `--remote` still gives a working pane instead of an empty one.
///
/// It carries the FACADE with it. It used to take no `facade` at all, so a
/// dispatched worker that landed here came up looking healthy while missing its
/// workspacer MCP tools, its role instructions and its `wks-result` contract —
/// and nothing said so, which reads from the manager's side as a worker that
/// inexplicably ignored its result schema. A silent partial-capability session
/// is worse than a failed spawn: the degradation is now both repaired (the MCP
/// servers are registered as config overrides on the TUI, exactly as
/// `start_appserver` does, and the role instructions ride the first prompt) and
/// VISIBLE (a warn log plus a notice pushed into the session's conversation, so
/// `get_conversation` shows it).
#[allow(clippy::too_many_arguments)]
async fn run_rollout_fallback(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    cwd: &str,
    model: Option<String>,
    effort: Option<String>,
    context_window: Option<u64>,
    bin: &str,
    yolo: bool,
    facade: &Facade,
    extras: &SpawnExtras,
    // Role instructions not yet delivered to the agent. Distinct from
    // `facade.instructions` because the ws path may already have consumed them:
    // `initial_prompts` below are ALREADY instruction-wrapped, so re-prepending
    // would send the contract twice.
    mut pending_instructions: Option<String>,
    // Prompts the user sent on the ws path that were never delivered (buffered
    // while waiting for the TUI's thread). Already echoed into the conversation
    // store and already instruction-wrapped — deliver them to the fallback TUI
    // instead of silently dropping a message the GUI shows as sent.
    initial_prompts: Vec<String>,
    // Whether the session that is degrading was asked for HEADLESS. Only the
    // wording of the ⚠️ notice changes: a headless caller was promised no
    // terminal, and one has just appeared, which is the part they need told.
    from_headless: bool,
    evidence: &mut DriverEvidence,
) -> anyhow::Result<()> {
    // Plain codex TUI (no `--remote`): it owns its own session and writes a rollout.
    let argv = fallback_tui_argv(
        bin,
        model.as_deref(),
        effort.as_deref(),
        context_window,
        yolo,
        session_id,
        facade,
        &extras.extra_args,
    );
    // The degraded path is where a dropped profile would hide longest — the
    // pane works, so nothing looks wrong — so it carries CODEX_HOME too.
    #[cfg(test)]
    evidence.before_registration();
    let registration = store.with_generation(session_id, evidence.generation, || {
        store.set_transport(session_id, crate::session::state::Transport::Pty);
        evidence.reason = DriverExit::FallbackSpawnFailed;
        let tui = super::spawn_attach_pty_owned(
            store,
            session_id,
            &argv,
            cwd,
            &extras.env,
            Some(evidence.generation),
        )
        .context("spawning fallback codex TUI")?;
        // Make the degradation visible. It is not a failure — the pane works — but
        // it is a different, thinner session than the one that was asked for, and
        // whoever dispatched it has to be able to see that.
        tracing::warn!(
            session = %session_id,
            facade = facade.mcp_url.is_some(),
            instructions = pending_instructions.is_some(),
            from_headless,
            "codex degraded to the rollout fallback (Term + transcript-tailed GUI): \
             structural approvals and token-level streaming are unavailable"
        );
        conv.push(
            session_id,
            vec![ConversationItem::AssistantText {
                text: if from_headless {
                    DEGRADED_FROM_HEADLESS_NOTICE.to_string()
                } else {
                    DEGRADED_NOTICE.to_string()
                },
                timestamp: None,
            }],
        );
        // Drive the GUI conversation from the rollout transcript.
        super::codex_rollout::spawn_tailer_owned(
            store.clone(),
            conv.clone(),
            session_id.to_string(),
            cwd.to_string(),
            Some(evidence.generation),
        );

        // GUI-composer prompts arrive here; write them into the TUI's PTY (there's no
        // RPC channel in this mode — approvals and everything else happen in the Term).
        let (tx, rx) = mpsc::unbounded_channel::<String>();
        store.register_managed_input(session_id, tx);
        Ok::<_, anyhow::Error>((tui, rx))
    });
    let Some(registration) = registration else {
        return Ok(());
    };
    let (tui, mut rx) = registration?;
    let mut tui_check = tokio::time::interval(std::time::Duration::from_secs(2));

    // Replay the undelivered ws-path prompts. They were already pushed into the
    // conversation store when first sent, so only the PTY write happens here. A
    // short grace period lets the fresh TUI bring up its composer (and enable
    // bracketed paste) before input lands — best-effort, like all PTY input.
    if !initial_prompts.is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        for text in &initial_prompts {
            write_prompt(&tui, text).await;
        }
    }

    loop {
        tokio::select! {
            msg = rx.recv() => match msg {
                Some(text) => {
                    // Echo verbatim, but prepend the role instructions (once) to
                    // what the agent actually receives — same contract as the ws
                    // path, which is what carries the `wks-result` schema.
                    if store.with_generation(session_id, evidence.generation, || {
                        conv.push(session_id, vec![ConversationItem::UserMessage { text: text.clone(), uuid: None, timestamp: None }]);
                    }).is_none() { break; }
                    let sent = with_instructions(&mut pending_instructions, text);
                    write_prompt(&tui, &sent).await;
                }
                None => { evidence.reason = DriverExit::InputClosed; break; },
            },
            _ = tui_check.tick() => {
                if !store.owns_generation(session_id, evidence.generation) { break; }
                if pty::has_exited(&tui) {
                    tracing::info!(session = %session_id, "codex fallback TUI exited; tearing down");
                    evidence.reason = DriverExit::TuiExited;
                    break;
                }
            }
        }
    }
    let _ = pty::signal_child(&tui, Signal::Sigkill);
    Ok(())
}

/// Argv for the fallback TUI. Same config overrides the app-server path applies
/// — model, reasoning effort, the bypass flag, and (the bit that used to go
/// missing) the facade's MCP servers.
#[allow(clippy::too_many_arguments)]
fn fallback_tui_argv(
    bin: &str,
    model: Option<&str>,
    effort: Option<&str>,
    context_window: Option<u64>,
    yolo: bool,
    session_id: &str,
    facade: &Facade,
    extra_args: &[String],
) -> Vec<String> {
    let mut argv = vec![bin.to_string()];
    argv.extend(codex_override_args(model, effort, context_window));
    if yolo {
        argv.push("--dangerously-bypass-approvals-and-sandbox".to_string());
    }
    // The workspacer MCP facade (and the daemon's AskUserQuestion shim) are
    // plain `-c mcp_servers.*` config overrides — the TUI takes them exactly
    // like the app-server does, so a fallback session keeps its tools.
    for (key, value) in facade_mcp_overrides(session_id, facade) {
        argv.push("-c".to_string());
        argv.push(format!("{key}={value}"));
    }
    // The profile's own argv last, so `codex -p <preset>` wins over the
    // defaults above rather than being shadowed by them.
    argv.extend(extra_args.iter().cloned());
    argv
}

fn codex_override_args(
    model: Option<&str>,
    effort: Option<&str>,
    context_window: Option<u64>,
) -> Vec<String> {
    let mut argv = Vec::new();
    if let Some(model) = model {
        argv.extend([
            "-c".to_string(),
            format!("model={}", Value::String(model.into())),
        ]);
    }
    if let Some(effort) = effort {
        argv.extend([
            "-c".to_string(),
            format!("model_reasoning_effort={}", Value::String(effort.into())),
        ]);
    }
    if let Some(window) = context_window {
        argv.extend(["-c".to_string(), format!("model_context_window={window}")]);
    }
    argv
}

/// What the conversation says when images had to go to codex as paths.
const MARKER_NOTICE: &str = "Images were sent to Codex as file paths (its thread was not ready), so it reads them from disk.";

/// JSON-RPC id for the one `skills/extraRoots/set` request. A string, so it can
/// never collide with the numeric ids the bootstrap and user turns count up.
const SKILL_ROOTS_RPC_ID: &str = "workspacer-skill-roots";

/// The request handing this session's skill directories to its app-server, or
/// None when the launcher sent none (an older desktop, or a provider default).
fn skill_roots_request(roots: &[String]) -> Option<Value> {
    (!roots.is_empty()).then(|| {
        json!({
            "jsonrpc": "2.0", "id": SKILL_ROOTS_RPC_ID, "method": "skills/extraRoots/set",
            "params": { "extraRoots": roots }
        })
    })
}

/// Prepend the role instructions (once) to what the agent actually receives.
/// The user's own message is echoed verbatim into the conversation separately;
/// this is only the wire text. Taking the Option is what makes it once-only —
/// the brief rides the first prompt of the session and nothing after it.
fn with_instructions(pending: &mut Option<String>, text: String) -> String {
    match pending.take() {
        Some(instr) => format!("{instr}\n\n{text}"),
        None => text,
    }
}

/// Write one prompt into a fallback TUI's PTY as a bracketed paste + Enter
/// (same as the Claude PTY path), so the TUI submits it instead of folding the
/// CR into the paste.
async fn write_prompt(tui: &Arc<pty::PtyHandle>, text: &str) {
    let body = text.trim_end_matches(['\r', '\n']);
    let mut bytes = b"\x1b[200~".to_vec();
    bytes.extend_from_slice(body.as_bytes());
    bytes.extend_from_slice(b"\x1b[201~\r");
    let _ = pty::write_bytes(tui, &bytes).await;
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_session(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    cwd: &str,
    model: Option<String>,
    effort: Option<String>,
    context_window: Option<u64>,
    bin: &str,
    yolo: bool,
    headless: bool,
    // A prior life's app-server thread to `thread/resume` instead of starting
    // fresh — headless only (the TUI can't rejoin an arbitrary thread).
    resume_thread: Option<String>,
    // Fork the source thread into a new one (`thread/fork`) instead of
    // starting fresh — headless only, like resume.
    fork: Option<CodexFork>,
    facade: &Facade,
    extras: &SpawnExtras,
    evidence: &mut DriverEvidence,
) -> anyhow::Result<()> {
    // Start the app-server + ws client. If that fails, the ws path is unavailable
    // for this Codex build (e.g. a version that dropped/renamed `app-server
    // --listen`, or won't bind/handshake) — degrade to the rollout hybrid rather
    // than leave the pane dead. The RPC path is preferred; this is the safety net.
    //
    // HEADLESS TAKES THE SAME NET, and that changed with the headless default.
    // It used to be a hard error here on the grounds that headless promises no
    // PTY — defensible while headless was a deliberate opt-in, and untenable now
    // that it is what a plain `codex` spawn resolves to (config `codex.transport`
    // ships 'stream'): the failure mode would be a dead pane for every user
    // whose codex build cannot serve `app-server --listen`, on the default path.
    // It is also what makes it safe to send Windows down this path at all — the
    // ws app-server was chosen because plain-TCP ws works there (see the module
    // header), but that has never been verified on a real Windows box, so the
    // unverified leg must degrade rather than fail.
    //
    // The degradation is LOUD and it MOVES THE SESSION: the transport stamp goes
    // back to Pty (the pane's Term view is gated on that stamp — the desktop
    // reads `session.transport` as the authority, so this is what makes the
    // terminal actually appear), a ⚠️ notice lands in the conversation, and the
    // warn log names the error. Nothing about it is silent, and nothing about it
    // leaves the caller holding a session it cannot talk to.
    //
    // For headless the app-server is the thread's creator, so the model/effort
    // overrides that hybrid mode sets on the TUI go on the server instead.
    let overrides = headless.then(|| (model.clone(), effort.clone(), context_window));
    let (mut child, ws_stream, ws_url) = match start_appserver(
        session_id, cwd, bin, facade, overrides, extras, evidence,
    )
    .await
    {
        Ok(t) => t,
        Err(err) => {
            evidence.record("appserver_start_failed");
            tracing::warn!(session = %session_id, headless, reason = ?evidence.reason,
                "codex app-server ws path unavailable — falling back to the rollout hybrid (Term + transcript-tailed GUI)");
            if evidence.cleanup.failed() {
                return Err(err);
            }
            return run_rollout_fallback(
                store,
                conv,
                session_id,
                cwd,
                model,
                effort,
                context_window,
                bin,
                yolo,
                facade,
                extras,
                // Nothing has been sent yet, so the whole role brief is still owed.
                facade.instructions.clone(),
                Vec::new(),
                headless,
                evidence,
            )
            .await;
        }
    };
    let (ws_write, mut ws_read) = ws_stream.split();

    // Serialize all outgoing JSON-RPC through one task that owns the ws sink, so
    // the several send sites (handshake, turns, approval replies) never contend
    // for the writer. Dropping `out_tx` (on return) closes the sink.
    let (out_tx, out_rx) = mpsc::unbounded_channel::<Value>();
    // JoinSet aborts its task on Drop too (driver cancellation/panic).
    let mut writer = tokio::task::JoinSet::new();
    writer.spawn(write_rpc(ws_write, out_rx));

    // The app server requires an `initialize` handshake before any other request.
    // Codex extras (background terminals, plan mode, review, goals, thread
    // name, Windows sandbox) — see `codex_extras`. The experimental opt-in is
    // the only thing that adds `capabilities` to `initialize`.
    let collaboration =
        super::codex_extras::collaboration_seed(model.as_deref(), effort.as_deref());
    let mut aux = super::codex_extras::Extras::new(
        session_id,
        cwd,
        extras.codex_experimental,
        collaboration.clone(),
    );
    let mut initialize = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "clientInfo": { "name": "workspacer", "version": "0.1" } }
    });
    if let Some(capabilities) = aux.initialize_capabilities() {
        initialize["params"]["capabilities"] = capabilities;
    }
    let _ = out_tx.send(initialize);
    aux.startup(&out_tx);
    // This session's Workspacer skills, before any thread exists. The setting is
    // server-wide, and this app-server serves only this session — so a hybrid
    // TUI attaching over `--remote` sees the same skills.
    if let Some(request) = skill_roots_request(&extras.skill_roots) {
        let _ = out_tx.send(request);
    }

    // The extras' own channels: the HTTP API's review/goal/name/sandbox
    // controls, and `sessions.taskStop` for background terminals.
    let (ctl_tx, mut ctl_rx) =
        mpsc::unbounded_channel::<crate::session::codex_controls::CodexControl>();
    let (stop_tx, mut stop_rx) =
        mpsc::unbounded_channel::<crate::session::store::ManagedTaskStop>();
    let mut ctl_open = true;
    let mut stop_open = true;

    #[cfg(test)]
    evidence.before_registration();
    let registration = store.with_generation(session_id, evidence.generation, || {
        store.register_codex_control(
            session_id,
            crate::session::codex_controls::CodexControlHandle {
                tx: ctl_tx,
                collaboration: collaboration.clone(),
            },
        );
        store.register_managed_task_control(
            session_id,
            crate::session::store::ManagedTaskControl {
                provider_pid: None,
                stop: stop_tx,
            },
        );
        // ONE prompt channel carrying each send's delivery (`steer`/`now`),
        // so messages reach the driver in the order they were sent.
        let (tx, rx) = mpsc::unbounded_channel::<ManagedPrompt>();
        store.register_managed_prompt(session_id, tx);
        let (dtx, drx) = mpsc::unbounded_channel::<crate::session::ManagedDecision>();
        store.register_managed_decision(session_id, dtx);
        // Live model/effort switch (POST /sessions/:id/model): applied to the
        // running thread via `thread/settings/update`, so subsequent turns — from
        // the GUI or the TUI — use the new model. No restart, thread untouched.
        let (mtx, mrx) = mpsc::unbounded_channel::<crate::session::ModelSwitch>();
        store.register_managed_model_switch(session_id, mtx);
        // Structural interrupt (POST /sessions/:id/signal SIGINT): `turn/interrupt`
        // stops the running turn while keeping the thread alive — same semantics as
        // the Claude stream driver's `interrupt` control request, and it works for
        // clients with no PTY to Ctrl-C into (mobile remote, the inbox, wks-tui).
        let (itx, irx) = mpsc::unbounded_channel::<()>();
        store.register_managed_interrupt(session_id, itx);
        // Structural answers to the questions this driver parks
        // (`item/tool/requestUserInput`), the same channel Claude's stream
        // driver answers AskUserQuestion through.
        let (atx, arx) = mpsc::unbounded_channel::<ManagedAnswer>();
        store.register_managed_answer(session_id, atx);
        // Conversation-history controls: `thread/compact/start`,
        // `thread/revert` and fork points (see `HistoryControls`).
        let (sctx, scrx) = mpsc::unbounded_channel::<ManagedSessionControl>();
        store.register_managed_session_control(session_id, sctx);
        // Live status: MCP server list/reload (see `codex_status`).
        let (sttx, strx) =
            mpsc::unbounded_channel::<crate::session::provider_status::StatusControl>();
        store.register_managed_status_control(session_id, sttx);
        // Approval policy, live-switchable via `/permission-mode`: the adapter
        // mediates every approval request on this ws path, so flipping the flag
        // takes effect on the next request without touching the session. A
        // yolo-spawned TUI bypasses approvals at the source, though — that
        // direction needs a restart (`spawned_yolo` records it). Headless never
        // spawns anything in bypass mode — yolo there is pure adapter mediation —
        // so ask↔yolo stay live-switchable in BOTH directions (spawned_yolo=false).
        let yolo_live = Arc::new(AtomicBool::new(yolo));
        store.register_managed_yolo(session_id, yolo_live.clone(), yolo && !headless);
        // The sandbox/approval posture that rides on every headless `turn/start`.
        // It shares `yolo_live` with the store, so a live `/permission-mode` flip
        // moves the REAL sandbox with the adapter's auto-accept instead of only
        // half of it.
        let policy =
            TurnPolicy::new(headless, yolo_live.clone()).with_collaboration(collaboration.clone());

        // Hybrid: the native TUI OWNS the thread — bare `codex --remote` creates and
        // runs it (a real, "running", resumable rollout) — then we rejoin it over
        // RPC (below) to drive the GUI, exactly the validated owner/rejoiner split.
        // The reverse (RPC `thread/start` here + TUI `resume`) fails because a
        // just-started thread has no rollout yet: "no rollout found for thread id …".
        // Model / YOLO are set on the thread's creator (the TUI) as config
        // overrides. Kept so we can kill it when the session ends.
        // Headless (stream transport): no TUI at all — this client creates the
        // thread itself via `thread/start` below, the GUI is the only surface.
        let tui_pty = if headless {
            None
        } else {
            spawn_codex_tui(
                store,
                session_id,
                evidence.generation,
                cwd,
                bin,
                &ws_url,
                model.as_deref(),
                effort.as_deref(),
                context_window,
                yolo,
                extras,
            )
        };

        (rx, drx, mrx, irx, arx, scrx, strx, policy, tui_pty)
    });
    let Some((
        mut rx,
        mut drx,
        mut mrx,
        mut irx,
        mut arx,
        mut scrx,
        mut status_rx,
        policy,
        tui_pty,
    )) = registration
    else {
        evidence.reason = DriverExit::Superseded;
        evidence.cleanup = child.cleanup().await;
        evidence.exit_status = child.exit_status;
        evidence.record("appserver_terminal");
        anyhow::ensure!(
            !evidence.cleanup.failed(),
            "superseded codex cleanup incomplete"
        );
        return Ok(());
    };
    aux.watch_yolo(policy.yolo.clone());

    let mut thread_id: Option<String> = resume_thread;
    // Whether our `thread/resume` has actually taken (we're receiving the thread's
    // live stream). The first resume can land before the TUI's thread is "running"
    // and fail, so we keep retrying until this flips true.
    let mut subscribed = false;
    let protocol_started = std::time::Instant::now();
    let mut readiness_logged = false;
    let mut pending_prompts: Vec<String> = Vec::new();
    // id 1 = initialize, 2 = thread/resume, 100 = thread/loaded/list poll,
    // 101 = thread/start (headless); the user's turns take ids from 3 up.
    let mut req_id: u64 = 2;
    // Headless bootstrap: no TUI to discover — this client starts the thread.
    // Sent right behind `initialize` (the out task serializes them in order);
    // `handle_message` picks the thread id off the id-101 response (or the
    // `thread/started` notification) and flushes any early prompts.
    // Resume: rejoin the prior life's persisted thread instead — the id-2
    // response handler flips `subscribed`, exactly like a hybrid rejoin. Its
    // conversation is pre-seeded from the rollout in spawn.rs, so the GUI
    // shows the history the app-server already has.
    if headless {
        // A bypassed headless session states the bypass to the app-server
        // itself — `sandbox` + `approvalPolicy` — instead of relying on the
        // adapter auto-accepting approval requests, which leaves codex's own
        // sandbox fully in force. RESUME MATTERS AS MUCH AS START: a resumed
        // thread never runs `thread/start`, so without the same params here a
        // resumed worker silently reverts to sandboxed. Non-bypassed sessions
        // send neither param and keep codex's resolved defaults.
        match (&thread_id, &fork) {
            (Some(tid), _) => {
                let _ = out_tx.send(thread_resume_request(tid, headless, yolo));
            }
            // Same id-101 bootstrap as `thread/start`: the fork's response
            // names the NEW thread exactly as a start's does.
            (None, Some(fork)) => {
                let _ = out_tx.send(thread_fork_request(fork, cwd, headless, yolo));
            }
            (None, None) => {
                let _ = out_tx.send(thread_start_request(cwd, headless, yolo));
            }
        }
    }
    let mut cur_mode = SessionMode::Input;
    let mut acc = UsageAcc::new();
    // OpenAI's wire never carries dollars; the token totals are cumulative,
    // so the status line prices them via the pricing table.
    acc.estimate_costs();
    // Codex's usage events never carry the model id — name it from the spawn
    // setting so the status line isn't blank (and the window-table fallback has
    // something to key on if the event omits `modelContextWindow`).
    acc.seed_model(model.as_deref());
    // Server requests awaiting the user (approvals when not YOLO, and
    // questions), FIFO — the JSON-RPC request id plus the display fields. A
    // queue (not a single slot) so two requests arriving before the user
    // answers don't drop the first and deadlock the agent; only the head is
    // surfaced as the store's pending, and a decision or answer resolves that
    // head (see `resolve_approval` / `resolve_question`). YOLO answers
    // approvals inline and never parks one here.
    let mut requests = ServerRequests::default();
    // Role instructions to prepend to the first turn only (supervisors).
    let mut pending_instructions: Option<String> = facade.instructions.clone();
    // A model/effort switch requested before the thread is joined can't be sent
    // yet (there's no thread to update), but the HTTP call already returned 200 —
    // stash it here and apply it the instant we subscribe rather than dropping it.
    let mut pending_switch: Option<crate::session::ModelSwitch> = None;
    // The running turn (which `turn/interrupt` and `turn/steer` must name),
    // our requests in flight, and messages waiting for a turn to take them.
    let mut input = TurnInput::default();
    // Which turn each of our messages landed in, for compact / revert / fork.
    let mut history = HistoryControls::default();
    // The skills its composer offers on `/` (asked again, reloading, once
    // the skill roots land, and whenever codex says they changed).
    input.ask_skills(&out_tx, false);
    // A closed answer channel (session terminating) only disables
    // its arm; the input channel closing is what ends the driver.
    let mut answers_open = true;
    // Poll `thread/loaded/list` until the TUI's thread appears, then rejoin it —
    // retrying the resume until we're actually subscribed. Bounded by a deadline
    // so a TUI that never creates a thread (or died at startup) can't busy-poll
    // for the daemon's life.
    let mut discover = tokio::time::interval(std::time::Duration::from_millis(300));
    // If we can't rejoin the TUI's thread within this window, the ws path is up
    // but its thread protocol drifted — fall back to the rollout hybrid rather
    // than sit on an empty GUI. Generous enough for a slow TUI cold-start.
    let discover_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut needs_fallback = false;
    // Watch the TUI (the thread owner) for death: if it exits while the app-server
    // lives, the session is dead and must tear down rather than run against a
    // dead thread. try_wait is cheap; a coarse tick is fine.
    let mut upkeep = tokio::time::interval(std::time::Duration::from_secs(1));
    let mut tui_check = tokio::time::interval(std::time::Duration::from_secs(2));
    // MCP server health and running hooks (see `codex_status`).
    let mut live_status = super::codex_status::CodexStatus::default();
    // A respawned driver starts with no hook of its previous life running.
    super::claude_status::reset(store, session_id);
    let mut status_open = true;

    let reason = 'driver: loop {
        let mut incoming: Option<ManagedPrompt> = None;
        tokio::select! {
            msg = ws_read.next() => match msg {
                Some(Ok(Message::Text(text))) => {
                    // One ws frame may carry one JSON-RPC object or several
                    // newline-delimited ones; handle each line independently.
                    for line in text.split('\n') {
                        let line = line.trim();
                        if line.is_empty() { continue; }
                        let Ok(value) = serde_json::from_str::<Value>(line) else { continue };
                        // Our history controls' answers never reach the
                        // turn machinery; a confirmed revert cuts the shown
                        // conversation where the dropped turns began.
                        if let Some(cut) = history.settle(&value) {
                            if let Some(uuid) = cut {
                                let cut = store.with_generation(session_id, evidence.generation, || {
                                    conv.truncate_before_user(session_id, &uuid);
                                });
                                if cut.is_none() { break 'driver DriverExit::Superseded; }
                            }
                            continue;
                        }
                        // Responses to the extras' own requests never reach the chat path.
                        match store.with_generation(session_id, evidence.generation, || {
                            aux.intercept(&value, store, conv, &out_tx, thread_id.as_deref())
                        }) {
                            None => break 'driver DriverExit::Superseded,
                            Some(true) => continue,
                            Some(false) => {}
                        }
                        if let Some(method) = value.get("method").and_then(Value::as_str) {
                            history.observe(method, value.get("params").unwrap_or(&Value::Null));
                        }
                        let applied = store.with_generation(session_id, evidence.generation, || {
                            if live_status.observe(&value, store, conv, session_id, thread_id.as_deref()) {
                                return;
                            }
                            handle_message(
                                &value, store, conv, session_id, &out_tx,
                                &mut thread_id, &mut subscribed, &mut pending_prompts, &mut req_id,
                                &mut cur_mode, &mut acc, &policy, &mut requests, &mut input,
                                &mut pending_switch, headless,
                            )
                        });
                        if applied.is_none() { break 'driver DriverExit::Superseded; }
                        if store.with_generation(session_id, evidence.generation, || {
                            aux.observe(&value, store, conv, &out_tx, thread_id.as_deref(), subscribed)
                        }).is_none() { break 'driver DriverExit::Superseded; }
                        if subscribed && !readiness_logged {
                            readiness_logged = true;
                            tracing::info!(session = %session_id, provider = "codex", stage = "thread_subscribed",
                                elapsed_ms = protocol_started.elapsed().as_millis() as u64, "spawn-timing");
                        }
                    }
                }
                Some(Ok(Message::Close(_))) => break DriverExit::WebsocketClose,
                None => break DriverExit::WebsocketEof,
                Some(Ok(_)) => {} // ping/pong/binary — ignore
                Some(Err(_)) => break DriverExit::WebsocketReadFailed,
            },
            // Drive discovery + rejoin until we're subscribed to the TUI's thread:
            // ask which threads are loaded (there's only ever one on this
            // per-session app-server) and (re)send `thread/resume` for it. The
            // first resume can precede the thread becoming "running", so we retry.
            // TUI-thread discovery is hybrid-only; headless started its own
            // thread and just waits for the id-101 response.
            _ = discover.tick(), if !subscribed && !needs_fallback && !headless => {
                if tokio::time::Instant::now() >= discover_deadline {
                    tracing::warn!(session = %session_id, "codex: couldn't rejoin the TUI thread in time; falling back to the rollout hybrid");
                    needs_fallback = true;
                    break DriverExit::DiscoveryExpired;
                } else {
                    match &thread_id {
                        None => {
                            let _ = out_tx.send(json!({ "jsonrpc": "2.0", "id": 100, "method": "thread/loaded/list", "params": {} }));
                        }
                        Some(tid) => {
                            let _ = out_tx.send(json!({ "jsonrpc": "2.0", "id": 2, "method": "thread/resume", "params": { "threadId": tid } }));
                        }
                    }
                }
            },
            _ = tui_check.tick(), if tui_pty.is_some() => {
                if tui_pty.as_ref().is_some_and(|h| pty::has_exited(h)) {
                    tracing::info!(session = %session_id, "codex TUI exited; tearing down session");
                    break DriverExit::TuiExited;
                }
            },
            msg = rx.recv() => match msg {
                Some(prompt) => incoming = Some(prompt),
                None => break DriverExit::InputClosed, // managed input dropped → terminated
            },
            decision = drx.recv() => match decision {
                Some(decision) => {
                    let Some(steer) = store.with_generation(session_id, evidence.generation, || {
                        resolve_approval(store, session_id, &out_tx, &mut requests, &mut cur_mode, &decision, input.turns.running())
                    }) else { break DriverExit::Superseded; };
                    // A deny's note follows the bare `decline` as a steer into
                    // the turn, through the same path a typed message takes.
                    if let Some(text) = steer {
                        incoming = Some(ManagedPrompt { text, delivery: Delivery::Steer, sender: MessageSender::Human, uuid: None, images: Vec::new() });
                    }
                }
                None => break DriverExit::DecisionClosed,
            },
            answer = arx.recv(), if answers_open => match answer {
                Some(answer) => {
                    if store.with_generation(session_id, evidence.generation, || {
                        if let Some(notice) = resolve_question(store, session_id, &out_tx, &mut requests, &mut cur_mode, &answer, input.turns.running()) {
                            apply_updates(store, conv, session_id, vec![AgentUpdate::Notice(notice)], &mut cur_mode, &mut acc);
                        }
                    }).is_none() { break DriverExit::Superseded; }
                }
                None => answers_open = false,
            },
            // Time-based upkeep: lapse non-blocking questions, and never let a
            // message wait forever on a turn that went silent.
            now = upkeep.tick() => {
                let now = now.into_std();
                if store.with_generation(session_id, evidence.generation, || {
                    expire_parked(store, session_id, &out_tx, &mut requests, &mut cur_mode, now, input.turns.running());
                    if let Some(tid) = thread_id.as_deref() {
                        input.watchdog(now, &out_tx, &mut req_id, tid, &policy);
                    }
                }).is_none() { break DriverExit::Superseded; }
            },
            control = status_rx.recv(), if status_open => match control {
                Some(control) => live_status.request(&out_tx, thread_id.as_deref(), control),
                None => status_open = false,
            },
            intr = irx.recv() => match intr {
                Some(()) => {
                    // Only meaningful once we're subscribed to the TUI's
                    // thread; before that there is no turn to interrupt. A
                    // turn still starting is interrupted when its id arrives.
                    if let Some(tid) = thread_id.as_deref().filter(|_| subscribed) {
                        match input.turns.request_interrupt() {
                            Some(turn) => input.send_interrupt(&out_tx, &mut req_id, tid, &turn),
                            None => tracing::debug!(session = %session_id, "codex interrupt: no running turn yet"),
                        }
                    }
                }
                None => break DriverExit::InterruptClosed,
            },
            switch = mrx.recv() => match switch {
                Some(sw) => {
                    // Settings live on the thread; partial params leave the
                    // rest untouched. Confirmation arrives as the
                    // `thread/settings/updated` notification (handled in
                    // `translate`), which refreshes the status-line model.
                    match &thread_id {
                        Some(tid) if subscribed => {
                            send_model_switch(&out_tx, &mut req_id, tid, &sw, &mut input);
                        }
                        // Not joined yet — stash it; `handle_message` applies it
                        // the moment the resume subscribes us to the thread.
                        _ => {
                            tracing::debug!(session = %session_id, "model switch requested before thread join — queued");
                            merge_pending_switch(&mut pending_switch, sw);
                        }
                    }
                }
                None => break DriverExit::ModelClosed,
            },
            control = scrx.recv() => {
                // A closed channel only means teardown is under way; the
                // input channel closing is what ends the driver.
                if let Some(control) = control {
                    history.act(control, thread_id.as_deref().filter(|_| subscribed), &out_tx, &mut req_id);
                }
            },
            control = ctl_rx.recv(), if ctl_open => match control {
                Some(control) => aux.control(control, &out_tx, thread_id.as_deref().filter(|_| subscribed)),
                None => ctl_open = false,
            },
            stop = stop_rx.recv(), if stop_open => match stop {
                Some(stop) => aux.stop_task(stop, &out_tx, thread_id.as_deref().filter(|_| subscribed)),
                None => stop_open = false,
            },
            result = writer.join_next() => break result.and_then(Result::ok).unwrap_or(DriverExit::WriterTaskFailed),
            status = child.exited() => {
                break if status.is_ok() { DriverExit::ChildExited } else { DriverExit::ChildWaitFailed };
            }
        }
        // A user message, from either send channel. Echo it verbatim, but
        // prepend the role instructions (once) to what's actually sent.
        if let Some(ManagedPrompt {
            text,
            delivery,
            images,
            ..
        }) = incoming
        {
            // The echo's uuid names this message to the history controls
            // once codex places it in a turn (see `HistoryControls`).
            let uuid = uuid::Uuid::new_v4().to_string();
            if store
                .with_generation(session_id, evidence.generation, || {
                    conv.push(
                        session_id,
                        vec![ConversationItem::UserMessage {
                            text: text.clone(),
                            uuid: Some(uuid.clone()),
                            timestamp: None,
                        }],
                    );
                    note_user_send(store, session_id, &mut cur_mode);
                })
                .is_none()
            {
                break DriverExit::Superseded;
            }
            let sent = with_instructions(&mut pending_instructions, text);
            history.expect(uuid, sent.clone());
            match &thread_id {
                Some(tid) => {
                    input.submit_images(&out_tx, &mut req_id, tid, sent, images, delivery, &policy)
                }
                // Thread not open yet — buffer the (already-wrapped) prompt;
                // the buffer is text, so images travel as path markers to the
                // uploads (the daemon's copies are not needed) — and say so.
                None => {
                    if !images.is_empty() {
                        crate::session::images::discard(&images);
                        apply_updates(
                            store,
                            conv,
                            session_id,
                            vec![AgentUpdate::Notice(MARKER_NOTICE.into())],
                            &mut cur_mode,
                            &mut acc,
                        );
                    }
                    pending_prompts.push(crate::session::images::with_markers(sent, &images))
                }
            }
        }
    };

    evidence.reason = reason;
    // Messages still waiting for a turn go to the rollout fallback as text,
    // their images as markers to the uploads; the daemon's copies go now.
    let held_images = input.held.iter().any(|held| !held.images.is_empty());
    let held_texts: Vec<String> = if needs_fallback {
        input
            .held
            .drain(..)
            .map(|held| crate::session::images::with_markers(held.text, &held.images))
            .collect()
    } else {
        Vec::new()
    };
    input.discard_images();

    // Tear down the ws attempt (app-server + the `--remote` TUI) before any
    // fallback, so the rollout path starts from a clean slate.
    writer.abort_all();
    // abort is idempotent even if the writer itself triggered teardown.
    evidence.cleanup = child.cleanup().await;
    evidence.exit_status = child.exit_status;
    evidence.record("appserver_terminal");
    if let Some(handle) = &tui_pty {
        let _ = pty::signal_child(handle, Signal::Sigkill);
    }

    if evidence.cleanup.failed() {
        anyhow::bail!(
            "codex owned app-server cleanup incomplete: {:?}",
            evidence.cleanup
        );
    }

    // The thread protocol drifted (ws up, but we never rejoined): degrade to the
    // rollout hybrid so the pane still works — carrying any prompts that were
    // buffered while waiting for the thread, so a message the GUI already shows
    // as sent still reaches the agent.
    if needs_fallback {
        // Anything still waiting for a turn has not reached the agent either.
        pending_prompts.extend(held_texts);
        if held_images {
            apply_updates(
                store,
                conv,
                session_id,
                vec![AgentUpdate::Notice(MARKER_NOTICE.into())],
                &mut cur_mode,
                &mut acc,
            );
        }
        return run_rollout_fallback(
            store,
            conv,
            session_id,
            cwd,
            model,
            effort,
            context_window,
            bin,
            yolo,
            facade,
            extras,
            // Whatever the ws path had not yet delivered. `pending_prompts` are
            // already instruction-wrapped, so this is `None` once the first one
            // consumed the brief.
            pending_instructions,
            pending_prompts,
            // Hybrid-only: `needs_fallback` is set exclusively in the
            // TUI-thread discovery arm, which is gated on `!headless`.
            false,
            evidence,
        )
        .await;
    }
    if reason == DriverExit::ChildExited
        && evidence.exit_status.is_some_and(|status| !status.success())
    {
        anyhow::bail!("codex app-server exited unsuccessfully");
    }
    if matches!(
        reason,
        DriverExit::WebsocketReadFailed
            | DriverExit::WebsocketWriteFailed
            | DriverExit::WriterTaskFailed
            | DriverExit::OutboundClosed
            | DriverExit::ChildWaitFailed
    ) {
        anyhow::bail!("codex driver ended: {reason:?}");
    }
    Ok(())
}

/// Launch the native Codex TUI in a PTY, connected over `--remote` to this
/// session's app-server. The TUI creates and owns the session's thread; the RPC
/// client rejoins it (see `run_session`), so the Term view and the RPC-driven GUI
/// are two views of one conversation. Best-effort: if it can't start, the GUI
/// still works and the Term is empty.
#[allow(clippy::too_many_arguments)]
fn spawn_codex_tui(
    store: &SessionStore,
    session_id: &str,
    generation: u64,
    cwd: &str,
    bin: &str,
    ws_url: &str,
    model: Option<&str>,
    effort: Option<&str>,
    context_window: Option<u64>,
    yolo: bool,
    extras: &SpawnExtras,
) -> Option<Arc<pty::PtyHandle>> {
    let mut argv = vec![bin.to_string(), "--remote".to_string(), ws_url.to_string()];
    // Model / reasoning effort are config overrides on the thread's creator;
    // YOLO bypasses the approval/sandbox prompts so the shared thread doesn't
    // block on them.
    argv.extend(codex_override_args(model, effort, context_window));
    if yolo {
        argv.push("--dangerously-bypass-approvals-and-sandbox".to_string());
    }
    argv.extend(extras.extra_args.iter().cloned());
    match super::spawn_attach_pty_owned(
        store,
        session_id,
        &argv,
        cwd,
        &extras.env,
        Some(generation),
    ) {
        Ok(h) => Some(h),
        Err(err) => {
            tracing::warn!(?err, session = %session_id, "codex TUI (--remote) failed; Term view unavailable");
            None
        }
    }
}

/// Poll the app-server's HTTP `/readyz` until it answers (or give up after ~10s).
async fn wait_ready(http_base: &str) -> anyhow::Result<()> {
    let client = reqwest::Client::new();
    // The server is usually up in ~100 ms. A 200 ms poll noticed it at 400 or
    // 600 ms, on every spawn; poll finely for the same ten-second budget.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if let Ok(resp) = client.get(format!("{http_base}/readyz")).send().await {
            if resp.status().is_success() {
                return Ok(());
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
    anyhow::bail!("codex app-server did not become ready in time")
}

#[allow(clippy::too_many_arguments)]
fn handle_message(
    value: &Value,
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    thread_id: &mut Option<String>,
    subscribed: &mut bool,
    pending_prompts: &mut Vec<String>,
    req_id: &mut u64,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    policy: &TurnPolicy,
    requests: &mut ServerRequests,
    input: &mut TurnInput,
    pending_switch: &mut Option<crate::session::ModelSwitch>,
    headless: bool,
) {
    // Track the running turn first: everything below (steering, a held
    // interrupt) needs its id.
    let held_interrupt = input.turns.observe(value, thread_id.as_deref());
    if let (Some(turn), Some(tid)) = (held_interrupt, thread_id.as_deref()) {
        input.send_interrupt(out_tx, req_id, tid, &turn);
    }
    handle_message_inner(
        value,
        store,
        conv,
        session_id,
        out_tx,
        thread_id,
        subscribed,
        pending_prompts,
        req_id,
        cur_mode,
        acc,
        policy,
        requests,
        input,
        pending_switch,
        headless,
    );
    match value.get("method").and_then(Value::as_str) {
        // The turn that read the images is over: their copies can go.
        Some("turn/completed" | "turn/failed") => input.reap_images(),
        Some("skills/changed") => input.ask_skills(out_tx, true),
        _ => {}
    }
    // Deliver whatever the turn state now allows: a held message steers into
    // a turn whose id just arrived, or starts the next turn once one ends.
    if let Some(tid) = thread_id.as_deref() {
        input.pump(out_tx, req_id, tid, policy);
    }
}

/// Flush prompts buffered before the thread existed, through the same steer
/// vs start rule as a live send.
fn flush_pending_prompts(
    out_tx: &mpsc::UnboundedSender<Value>,
    req_id: &mut u64,
    thread_id: &str,
    pending_prompts: &mut Vec<String>,
    input: &mut TurnInput,
    policy: &TurnPolicy,
) {
    for text in std::mem::take(pending_prompts) {
        input.submit(out_tx, req_id, thread_id, text, Delivery::Steer, policy);
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_message_inner(
    value: &Value,
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    out_tx: &mpsc::UnboundedSender<Value>,
    thread_id: &mut Option<String>,
    subscribed: &mut bool,
    pending_prompts: &mut Vec<String>,
    req_id: &mut u64,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
    policy: &TurnPolicy,
    requests: &mut ServerRequests,
    input: &mut TurnInput,
    pending_switch: &mut Option<crate::session::ModelSwitch>,
    headless: bool,
) {
    // A response to one of our requests:
    //  - a user turn (`turn/start` / `turn/steer`), a live switch
    //    (`thread/settings/update`) or a `turn/interrupt`: tracked by id in
    //    `input`, so an ERROR to one is surfaced (or a refused steer is
    //    re-delivered) instead of dropped. Checked first, so a counter that
    //    climbs to 100/101 can never be mistaken for the bootstrap ids.
    //  - `thread/loaded/list` (id=100): `result.data` lists thread ids loaded in
    //    this per-session app-server — the one the TUI created. Rejoin it
    //    (`thread/resume`), which for a *running* thread subscribes us to its live
    //    stream so the GUI mirrors the TUI.
    //  - `thread/resume` (id=2): success means we're subscribed; an error (e.g. the
    //    thread wasn't "running" yet) is logged and the discover loop retries.
    //  - `thread/start` (id=101, headless only): we created the thread, so its
    //    success is both the thread id AND the subscription (the starter gets the
    //    live stream). Its failure is fatal for the pane — there is no TUI thread
    //    to fall back to — so surface it in the conversation.
    if value.get("id").is_some()
        && value.get("method").is_none()
        && (value.get("result").is_some() || value.get("error").is_some())
    {
        if value.get("id").and_then(Value::as_str) == Some(SKILL_ROOTS_RPC_ID) {
            // An older Codex without the method still runs; the launcher's
            // instruction line names the skill files, so this only costs native
            // discovery — say so instead of failing the session.
            if let Some(err) = value.get("error") {
                tracing::warn!(session = %session_id, error = %err,
                    "codex skills/extraRoots/set failed — Workspacer skills reach this session only through its instructions");
            }
            input.ask_skills(out_tx, true);
            return;
        }
        if let Some(asked) = value
            .get("id")
            .and_then(Value::as_str)
            .and_then(crate::session::slash_commands::codex_skills_answer)
        {
            if asked != input.skills_asked {
                return; // a stale answer: a newer ask is outstanding
            }
            match value.get("result") {
                Some(result) => store.set_slash_commands(
                    session_id,
                    crate::session::slash_commands::from_codex_skills(result),
                ),
                None => tracing::debug!(session = %session_id, error = ?value.get("error"),
                    "codex skills/list failed — no skills in the composer menu"),
            }
            return;
        }
        let id = value.get("id").and_then(Value::as_u64);
        if let Some(updates) = id.and_then(|id| input.on_response(id, value, session_id)) {
            if !updates.is_empty() {
                apply_updates(store, conv, session_id, updates, cur_mode, acc);
            }
            return;
        }
        if id == Some(1) {
            // `initialize` refused: nothing else on this connection will work,
            // and the user should see why rather than an empty pane.
            if let Some(err) = value.get("error") {
                tracing::error!(session = %session_id, error = %err, "codex initialize failed");
                let msg = error_message(Some(err)).unwrap_or_else(|| err.to_string());
                apply_updates(
                    store,
                    conv,
                    session_id,
                    vec![AgentUpdate::Error(format!(
                        "codex initialize failed: {msg}"
                    ))],
                    cur_mode,
                    acc,
                );
            }
            return;
        }
        if id == Some(2) {
            if let Some(err) = value.get("error") {
                tracing::warn!(session = %session_id, error = %err, "codex thread/resume failed; retrying");
            } else {
                *subscribed = true;
                tracing::info!(session = %session_id, thread = ?thread_id, "codex: rejoined thread — GUI stream subscribed");
                if let (Some(sw), Some(tid)) = (pending_switch.take(), thread_id.as_deref()) {
                    send_model_switch(out_tx, req_id, tid, &sw, input);
                }
            }
        }
        // Only the ONE bootstrap `thread/start` uses id 101, and it completes
        // before any thread exists. Once a thread is established, an id-101
        // response can only be a user turn / live switch whose ever-incrementing
        // counter reached 101 — do NOT misroute it through the thread/start
        // handler (it would surface a spurious failure or re-capture a thread id).
        if id == Some(101) && thread_id.is_none() {
            if let Some(err) = value.get("error") {
                tracing::error!(session = %session_id, error = %err, "codex thread/start failed — headless session has no thread");
                apply_updates(
                    store,
                    conv,
                    session_id,
                    vec![AgentUpdate::Error(format!(
                        "codex thread/start failed: {err}"
                    ))],
                    cur_mode,
                    acc,
                );
            } else if let Some(tid) = thread_id_of(value.get("result")) {
                *thread_id = Some(tid.clone());
                *subscribed = true;
                super::codex_rollout::record_thread(session_id, &tid);
                tracing::info!(session = %session_id, thread = %tid, "codex: headless thread started");
                if let Some(sw) = pending_switch.take() {
                    send_model_switch(out_tx, req_id, tid.as_str(), &sw, input);
                }
                flush_pending_prompts(out_tx, req_id, &tid, pending_prompts, input, policy);
            }
            return;
        }
        if thread_id.is_none() {
            if let Some(tid) = value
                .get("result")
                .and_then(|r| r.get("data"))
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
            {
                *thread_id = Some(tid.to_string());
                super::codex_rollout::record_thread(session_id, tid);
                tracing::info!(session = %session_id, thread = %tid, "codex: discovered TUI thread, resuming");
                let _ = out_tx.send(json!({
                    "jsonrpc": "2.0", "id": 2, "method": "thread/resume",
                    "params": { "threadId": tid }
                }));
                // Flush any prompts that arrived before the thread was found.
                flush_pending_prompts(out_tx, req_id, tid, pending_prompts, input, policy);
            }
        }
        return;
    }

    let Some(method) = value.get("method").and_then(Value::as_str) else {
        return;
    };
    let params = value.get("params").cloned().unwrap_or(Value::Null);

    // Headless belt-and-braces: if the id-101 response shape didn't carry the
    // thread id (wire drift), the `thread/started` notification names it.
    // Hybrid must NOT take this path — there the notification just means the
    // TUI's thread exists, not that we're subscribed to its stream.
    if headless && thread_id.is_none() && method == "thread/started" {
        if let Some(tid) = thread_id_of(Some(&params)) {
            *thread_id = Some(tid.clone());
            *subscribed = true;
            super::codex_rollout::record_thread(session_id, &tid);
            tracing::info!(session = %session_id, thread = %tid, "codex: headless thread started (via notification)");
            if let Some(sw) = pending_switch.take() {
                send_model_switch(out_tx, req_id, tid.as_str(), &sw, input);
            }
            flush_pending_prompts(out_tx, req_id, &tid, pending_prompts, input, policy);
        }
    }

    // Receiving any turn/item stream event proves the resume took, even if we
    // missed its response — stop the discover/retry loop.
    if !*subscribed && (method.starts_with("turn/") || method.starts_with("item/")) {
        *subscribed = true;
        if let (Some(sw), Some(tid)) = (pending_switch.take(), thread_id.as_deref()) {
            send_model_switch(out_tx, req_id, tid, &sw, input);
        }
    }

    let mut updates = translate(method, &params);
    // Approval cards must NOT flow through `apply_updates`: the store's pending
    // is a single slot, so a second request would overwrite the displayed card
    // while the decision channel answers FIFO — the user could approve a command
    // whose card they never saw. Strip the card fields out here and park them
    // WITH the request id below; only the queue head is ever surfaced.
    let mut approval_card: Option<(Option<String>, Option<String>, Value)> = None;
    updates.retain(|u| match u {
        AgentUpdate::PermissionPending {
            tool, summary, raw, ..
        } => {
            approval_card = Some((tool.clone(), summary.clone(), raw.clone()));
            false
        }
        _ => true,
    });
    if !updates.is_empty() {
        apply_updates(store, conv, session_id, updates, cur_mode, acc);
    }

    match method {
        // The server answered or cleared one of its requests (answered
        // elsewhere — the hybrid TUI — or voided by a turn start, completion
        // or interrupt): its card must go, or the user is left answering a
        // request that no longer exists.
        "serverRequest/resolved" => {
            if let Some(rid) = params.get("requestId").filter(|v| !v.is_null()) {
                let running = input.turns.running();
                drop_parked(store, session_id, requests, cur_mode, running, |r| {
                    &r.id == rid
                });
            }
        }
        // The turn is over, and with it every request it raised — even when
        // its `serverRequest/resolved` is missed — and every request of the
        // same thread (one turn at a time: an older one is stale). The `Idle`
        // above already released the card, so a request still parked (another
        // thread's) must be put back on it. Legacy `turn/failed` alike.
        "turn/completed" | "turn/failed" if !requests.queue.is_empty() => {
            let ended = params
                .pointer("/turn/id")
                .or_else(|| params.get("turnId"))
                .and_then(Value::as_str);
            let thread = params.get("threadId").and_then(Value::as_str);
            requests.queue.retain(|r| {
                let of_turn = ended.is_some() && r.turn_id.as_deref() == ended;
                let of_thread = thread.is_some() && r.thread_id.as_deref() == thread;
                !(of_turn || of_thread)
            });
            if let Some(head) = requests.queue.front() {
                surface_parked(store, session_id, cur_mode, head);
            }
        }
        _ => {}
    }

    // Server→client *requests* (they carry an id) must be answered or the
    // agent blocks — headless answers every one, including methods we do not
    // implement; hybrid leaves what we cannot show to the TUI.
    if value.get("id").is_some_and(|id| !id.is_null()) {
        handle_server_request(
            value,
            method,
            &params,
            approval_card,
            store,
            conv,
            session_id,
            out_tx,
            cur_mode,
            acc,
            policy,
            requests,
            headless,
        );
    }
}

/// The thread id wherever a `thread/start` result or `thread/started`
/// notification carries it: `{threadId}`, `{thread_id}`, or `{thread: {id}}`.
/// `pub(crate)` so daemon::heartbeat's throwaway app-server run shares it.
pub(crate) fn thread_id_of(v: Option<&Value>) -> Option<String> {
    let v = v?;
    v.get("threadId")
        .or_else(|| v.get("thread_id"))
        .or_else(|| v.get("thread").and_then(|t| t.get("id")))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// Codex's own sandbox vocabulary. `thread/start` and `thread/resume` take a
/// bare [`SandboxMode`] string under `sandbox`; `turn/start` takes a tagged
/// [`SandboxPolicy`] object under `sandboxPolicy`. Same concept, two shapes —
/// both read off codex 0.149's generated JSON schema (`codex app-server
/// generate-json-schema --out …`, `v2/ThreadStartParams.json` /
/// `v2/TurnStartParams.json`).
const SANDBOX_MODE_FULL: &str = "danger-full-access";
/// `AskForApproval`. `never` is codex's "don't ask me anything"; `on-request`
/// is its ordinary ask-when-needed posture.
const APPROVAL_NEVER: &str = "never";
const APPROVAL_ON_REQUEST: &str = "on-request";

/// Whether a *headless* thread should be created (`thread/start`) or rejoined
/// (`thread/resume`) with the bypass overrides, and which ones.
///
/// `None` means "send neither param", which is the whole point of the split: a
/// session spawned WITHOUT the bypass grant must keep whatever codex's own
/// config resolves for its cwd — untouched, exactly as before this existed.
///
/// Hybrid always answers `None`: there the native TUI creates the thread and
/// already carries `--dangerously-bypass-approvals-and-sandbox` itself, so the
/// bypass is real at the source and ours would be redundant.
fn thread_bypass_params(headless: bool, yolo: bool) -> Option<(&'static str, &'static str)> {
    (headless && yolo).then_some((SANDBOX_MODE_FULL, APPROVAL_NEVER))
}

/// Apply [`thread_bypass_params`] to a `thread/start` / `thread/resume` params
/// object in place.
fn apply_thread_bypass(params: &mut Value, headless: bool, yolo: bool) {
    if let Some((sandbox, approval)) = thread_bypass_params(headless, yolo) {
        params["sandbox"] = json!(sandbox);
        params["approvalPolicy"] = json!(approval);
    }
}

/// The headless bootstrap `thread/start` (id 101) — this client creates the
/// thread, so the bypass has to be stated here.
fn thread_start_request(cwd: &str, headless: bool, yolo: bool) -> Value {
    let mut params = json!({ "cwd": cwd });
    apply_thread_bypass(&mut params, headless, yolo);
    json!({ "jsonrpc": "2.0", "id": 101, "method": "thread/start", "params": params })
}

/// A fork of another session's thread: `thread/fork {threadId, lastTurnId?}`
/// (0.159 `ThreadForkParams`; `lastTurnId` is the last turn kept, inclusive).
/// The experimental `beforeTurnId` is not used: this client does not opt into
/// the experimental API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexFork {
    pub thread: String,
    pub last_turn_id: Option<String>,
}

/// The headless bootstrap `thread/fork` (id 101, in place of `thread/start`),
/// with the same sandbox/approval overrides a start states.
fn thread_fork_request(fork: &CodexFork, cwd: &str, headless: bool, yolo: bool) -> Value {
    let mut params = json!({ "threadId": fork.thread, "cwd": cwd });
    if let Some(turn) = &fork.last_turn_id {
        params["lastTurnId"] = json!(turn);
    }
    apply_thread_bypass(&mut params, headless, yolo);
    json!({ "jsonrpc": "2.0", "id": 101, "method": "thread/fork", "params": params })
}

/// The headless `thread/resume` (id 2) — the resume path skips `thread/start`
/// entirely, so it needs the same overrides or a resumed bypassed worker comes
/// back sandboxed.
fn thread_resume_request(thread_id: &str, headless: bool, yolo: bool) -> Value {
    let mut params = json!({ "threadId": thread_id });
    apply_thread_bypass(&mut params, headless, yolo);
    json!({ "jsonrpc": "2.0", "id": 2, "method": "thread/resume", "params": params })
}

/// The sandbox/approval posture this session stamps on every `turn/start`.
///
/// Two flags, not one, because the directions are asymmetric. `yolo` is the
/// live `/permission-mode` state (the same `AtomicBool` the store flips).
/// `engaged` latches the first moment the session was ever bypassed — at spawn,
/// or later via a live `ask → yolo` flip.
///
/// Before the latch flips we send NO sandbox or approval params at all, so an
/// un-bypassed session keeps codex's own resolved defaults and is never widened
/// by us. After it flips we own the posture and must state it explicitly in
/// *both* directions: a `yolo → ask` flip that only cleared the adapter's
/// auto-accept would leave the thread sitting at `danger-full-access` while the
/// UI reported `ask` — the two halves diverging, which is worse than either.
///
/// Turn-scoped rather than live because a sandbox only governs what a turn
/// *executes*, and codex applies `turn/start`'s override "for this turn and
/// subsequent turns". A flip lands on the next turn; nothing runs between turns.
///
/// Hybrid stamps nothing, ever — see [`thread_bypass_params`].
struct TurnPolicy {
    headless: bool,
    yolo: Arc<AtomicBool>,
    engaged: Arc<AtomicBool>,
    /// Plan-mode state (`collaborationMode`, experimental opt-in) — see
    /// `codex_extras::stamp_turn`. Rides on hybrid turns too.
    collaboration: Option<Arc<crate::session::codex_controls::CollaborationShared>>,
}

impl TurnPolicy {
    fn new(headless: bool, yolo: Arc<AtomicBool>) -> Self {
        let engaged = Arc::new(AtomicBool::new(yolo.load(Ordering::Relaxed)));
        Self {
            headless,
            yolo,
            engaged,
            collaboration: None,
        }
    }

    fn with_collaboration(
        mut self,
        collaboration: Arc<crate::session::codex_controls::CollaborationShared>,
    ) -> Self {
        self.collaboration = Some(collaboration);
        self
    }

    /// Is the adapter currently auto-accepting approval requests?
    fn bypassing(&self) -> bool {
        self.yolo.load(Ordering::Relaxed)
    }

    /// `(sandboxPolicy, approvalPolicy)` for a `turn/start`, or `None` to send
    /// neither. Reads the live flag (and latches it), so it reflects a
    /// `/permission-mode` switch made since the last turn.
    fn turn_params(&self) -> Option<(Value, &'static str)> {
        if !self.headless {
            return None;
        }
        let yolo = self.bypassing();
        if yolo {
            self.engaged.store(true, Ordering::Relaxed);
        } else if !self.engaged.load(Ordering::Relaxed) {
            // Never bypassed — leave codex's defaults alone.
            return None;
        }
        Some(if yolo {
            (json!({ "type": "dangerFullAccess" }), APPROVAL_NEVER)
        } else {
            // Re-tightened after a bypass. We can't restore the unknown
            // pre-bypass default, so state codex's ordinary posture explicitly
            // — a narrowing from full access, and honest about what it is.
            (json!({ "type": "workspaceWrite" }), APPROVAL_ON_REQUEST)
        })
    }
}

/// Build a `turn/start` request. Headless sessions carry the sandbox/approval
/// posture on every turn (see [`TurnPolicy`]); hybrid carries neither.
#[cfg(test)]
fn turn_start_request(id: u64, thread_id: &str, text: &str, policy: &TurnPolicy) -> Value {
    turn_start_request_with(id, thread_id, text, &[], policy)
}

/// [`turn_start_request`] with attached uploads as `localImage` items.
fn turn_start_request_with(
    id: u64,
    thread_id: &str,
    text: &str,
    images: &[crate::session::images::ImageInput],
    policy: &TurnPolicy,
) -> Value {
    let mut params = json!({
        "threadId": thread_id,
        "input": crate::session::images::codex_input(text, images)
    });
    if let Some((sandbox, approval)) = policy.turn_params() {
        params["sandboxPolicy"] = sandbox;
        params["approvalPolicy"] = json!(approval);
    }
    super::codex_extras::stamp_turn(&mut params, policy.collaboration.as_deref());
    json!({ "jsonrpc": "2.0", "id": id, "method": "turn/start", "params": params })
}

/// The in-flight turn's id. `turn/interrupt` requires it alongside the thread
/// id (checked against `codex app-server generate-json-schema`, 0.159): a bare
/// `{threadId}` is rejected as invalid params, so Stop silently did nothing.
/// An interrupt requested between our `turn/start` and the turn's id arriving
/// is held and sent the moment the id is known; one requested while no turn is
/// running or starting is dropped rather than aimed at a future turn.
#[derive(Debug, Default)]
struct TurnTracker {
    active: Option<String>,
    /// A `turn/start` of ours has not yet produced a turn id.
    starting: bool,
    interrupt_wanted: bool,
    /// Last finished turn, so a late `turn/start` response cannot revive it.
    finished: Option<String>,
    /// When our thread last showed turn activity (any `turn/*` or `item/*`
    /// notification). Bounds how long a message may wait on a turn that may
    /// have ended unseen — see [`TurnInput::watchdog`].
    last_activity: Option<std::time::Instant>,
}

impl TurnTracker {
    fn sent_turn(&mut self) {
        self.starting = true;
    }

    /// Our `turn/start` was rejected: no turn is coming, so a held interrupt
    /// has nothing to land on.
    fn start_failed(&mut self) {
        self.starting = false;
        self.interrupt_wanted = false;
    }

    /// Stop believing a turn is running or starting: the server said there is
    /// none, or it has been silent too long to trust a turn we never saw end.
    fn forget(&mut self) {
        if let Some(id) = self.active.take() {
            self.finished = Some(id);
        }
        self.starting = false;
        self.interrupt_wanted = false;
    }

    fn running(&self) -> bool {
        self.active.is_some() || self.starting
    }

    /// Fold one app-server message. Returns a held interrupt's turn id once
    /// that turn is known. A notification naming ANOTHER thread (a sub-agent's
    /// turn) is ignored: its turns are not ours to steer or interrupt.
    fn observe(&mut self, value: &Value, thread_id: Option<&str>) -> Option<String> {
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

    fn started(&mut self, id: String) -> Option<String> {
        self.starting = false;
        self.active = Some(id.clone());
        std::mem::take(&mut self.interrupt_wanted).then_some(id)
    }

    /// The turn to interrupt now, or `None` (held until the starting turn's id
    /// arrives, or dropped when nothing is running).
    fn request_interrupt(&mut self) -> Option<String> {
        if let Some(id) = &self.active {
            return Some(id.clone());
        }
        self.interrupt_wanted = self.starting;
        None
    }
}

/// One of our own requests awaiting its response, so a JSON-RPC error to it is
/// surfaced — or, for a steer, recovered — instead of silently dropped.
#[derive(Debug)]
enum Inflight {
    TurnStart,
    Steer {
        text: String,
        /// Attached uploads (`localImage` items), re-sent with a refused steer.
        images: Vec<crate::session::images::ImageInput>,
        expected: String,
        attempts: u8,
        since: std::time::Instant,
    },
    ModelSwitch,
    Interrupt,
}

/// A user message waiting for a turn that can take it.
#[derive(Debug)]
struct Held {
    text: String,
    /// Uploads to send as `localImage` items ahead of the text.
    images: Vec<crate::session::images::ImageInput>,
    /// Deliver only once no turn is running (`turn/start`), never as a steer:
    /// a `delivery: "now"` send waiting out its interrupt, or a steer the
    /// running turn refused as not steerable (a review or compaction turn).
    after_turn: bool,
    attempts: u8,
    /// When it began waiting, for [`TurnInput::watchdog`].
    since: std::time::Instant,
}

/// A refused steer is retried against whatever turn is running at most this
/// many times; after that it goes out as a `turn/start`, which codex 0.159
/// itself starts OR steers (`start_or_steer_turn`) depending on whether a turn
/// is running — so it lands either way.
const MAX_STEER_ATTEMPTS: u8 = 3;

/// How long a held message may wait on a turn that shows no sign of life
/// before it is sent as a `turn/start` anyway. A turn we never saw end (a
/// missed `turn/completed`) would otherwise hold it forever. Generous, because
/// a long silent tool call is a legitimate quiet turn — and a `turn/start`
/// into a turn that IS still running steers it rather than racing it.
const STALLED_TURN: std::time::Duration = std::time::Duration::from_secs(60);

/// How many sends / turns [`HistoryControls`] remembers.
const HISTORY_KEPT: usize = 256;

/// What the conversation-history controls (`thread/compact/start`,
/// `thread/revert`, a fork point) need to know about this thread: which turn
/// each of our user messages landed in, and the order turns started in.
///
/// A user message is named by the uuid on its conversation echo. Codex names
/// the turn only later, on the `userMessage` item it creates for the input
/// (`item/started {turnId, item: {type: "userMessage", content}}`), so sends
/// wait in `expected` until an item with the same text claims them, oldest
/// first. Only this driver life's turns are known: a resumed session's
/// earlier turns have no uuids here.
#[derive(Debug, Default)]
struct HistoryControls {
    /// (echo uuid, text as sent), oldest first.
    expected: VecDeque<(String, String)>,
    /// (echo uuid, turn id), oldest first.
    user_turns: VecDeque<(String, String)>,
    /// Turn ids in start order.
    turns: VecDeque<String>,
    /// Codex `userMessage` item ids that already claimed a send.
    claimed: VecDeque<String>,
    /// Our control requests awaiting their JSON-RPC response, by request id.
    waiting: HashMap<u64, ControlWait>,
}

#[derive(Debug)]
enum ControlWait {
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

fn bounded_push<T>(queue: &mut VecDeque<T>, value: T) {
    if queue.len() == HISTORY_KEPT {
        queue.pop_front();
    }
    queue.push_back(value);
}

impl HistoryControls {
    fn expect(&mut self, uuid: String, sent: String) {
        bounded_push(&mut self.expected, (uuid, sent));
    }

    /// Learn turns and user-message placement from one notification.
    fn observe(&mut self, method: &str, params: &Value) {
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
                    return;
                }
                let Some(turn) = params.get("turnId").and_then(Value::as_str) else {
                    return;
                };
                // One codex item claims ONE send, once: `item/started` claims
                // it, and the same item's `item/completed` only stands in when
                // the start was missed. Claiming on both let one item take two
                // identical sends and misplace every later one.
                let item_id = item.get("id").and_then(Value::as_str).unwrap_or_default();
                if !item_id.is_empty() {
                    if self.claimed.iter().any(|seen| seen == item_id) {
                        return;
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
                if let Some(at) = self.expected.iter().position(|(_, sent)| *sent == text) {
                    if let Some((uuid, _)) = self.expected.remove(at) {
                        bounded_push(&mut self.user_turns, (uuid, turn.to_string()));
                    }
                }
            }
            _ => {}
        }
    }

    fn turn_of(&self, user_message_id: &str) -> Option<&str> {
        self.user_turns
            .iter()
            .find(|(uuid, _)| uuid == user_message_id)
            .map(|(_, turn)| turn.as_str())
    }

    /// The first of our user messages that landed in `turn`.
    fn first_user_in(&self, turn: &str) -> Option<&str> {
        self.user_turns
            .iter()
            .find(|(_, t)| t == turn)
            .map(|(uuid, _)| uuid.as_str())
    }

    /// The fork point for "continue from before this user message": the turn
    /// before the message's turn, which `thread/fork` keeps through
    /// (`lastTurnId`, inclusive).
    fn fork_point(&self, user_message_id: &str) -> Result<Value, String> {
        let turn = self.turn_of(user_message_id).ok_or_else(|| {
            "that message's turn is unknown to this session (sent before a resume or not yet started)".to_string()
        })?;
        let at = self
            .turns
            .iter()
            .position(|t| t == turn)
            .ok_or_else(|| "that message's turn is unknown to this session".to_string())?;
        match at.checked_sub(1).and_then(|i| self.turns.get(i)) {
            Some(previous) => Ok(json!({ "lastTurnId": previous })),
            None => Err("nothing comes before that message: start a fresh session instead".into()),
        }
    }

    /// Carry out one control. Requests go out with ids from the shared
    /// counter; their answers come back through [`Self::settle`].
    fn act(
        &mut self,
        control: ManagedSessionControl,
        thread_id: Option<&str>,
        out_tx: &mpsc::UnboundedSender<Value>,
        req_id: &mut u64,
    ) {
        let ManagedSessionControl { action, reply } = control;
        if let SessionControlAction::RewindFiles { .. } = action {
            let _ = reply.send(Err(
                "Codex does not checkpoint files; claude.revert drops turns from the thread but leaves files as they are".into(),
            ));
            return;
        }
        if let SessionControlAction::ForkPoint { user_message_id } = &action {
            let _ = reply.send(self.fork_point(user_message_id));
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
                        "that message's turn is unknown to this session (sent before a resume or not yet started); name the turn with beforeTurnId".into(),
                    ));
                    return;
                };
                let from_user =
                    user_message_id.or_else(|| self.first_user_in(&turn).map(str::to_owned));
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
            SessionControlAction::RewindFiles { .. } | SessionControlAction::ForkPoint { .. } => {}
        }
    }

    /// If `value` answers one of our control requests, settle it and return
    /// the user message the conversation should now be cut before (a
    /// successful revert). `None` = not ours, or nothing to cut.
    fn settle(&mut self, value: &Value) -> Option<Option<String>> {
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
struct TurnInput {
    turns: TurnTracker,
    inflight: HashMap<u64, Inflight>,
    held: VecDeque<Held>,
    /// Images already handed to codex (`localImage` copies the daemon owns),
    /// deleted once the turn that read them ends ([`Self::reap_images`]).
    sent_images: Vec<crate::session::images::ImageInput>,
    /// The latest `skills/list` asked for; an older answer is stale.
    skills_asked: u64,
}

impl TurnInput {
    fn track(&mut self, id: u64, request: Inflight) {
        self.inflight.insert(id, request);
    }

    /// Delete the daemon's image copies codex has read: those sent with a
    /// turn that has now ended, unless a refused steer still carries them.
    fn reap_images(&mut self) {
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
    fn discard_images(&mut self) {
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
    fn ask_skills(&mut self, out_tx: &mpsc::UnboundedSender<Value>, force_reload: bool) {
        self.skills_asked += 1;
        let _ = out_tx.send(crate::session::slash_commands::codex_skills_request(
            self.skills_asked,
            force_reload,
        ));
    }

    fn steer_pending(&self) -> bool {
        self.inflight
            .values()
            .any(|r| matches!(r, Inflight::Steer { .. }))
    }

    /// Accept a user message for `thread_id`. `Delivery::Now` interrupts the
    /// running (or starting) turn and holds the message for the next one.
    fn submit(
        &mut self,
        out_tx: &mpsc::UnboundedSender<Value>,
        req_id: &mut u64,
        thread_id: &str,
        text: String,
        delivery: Delivery,
        policy: &TurnPolicy,
    ) {
        self.submit_images(
            out_tx,
            req_id,
            thread_id,
            text,
            Vec::new(),
            delivery,
            policy,
        );
    }

    /// [`Self::submit`] with attached uploads, delivered as `localImage`
    /// input items on whichever `turn/start` or `turn/steer` carries it.
    #[allow(clippy::too_many_arguments)]
    fn submit_images(
        &mut self,
        out_tx: &mpsc::UnboundedSender<Value>,
        req_id: &mut u64,
        thread_id: &str,
        text: String,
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
            text,
            images,
            after_turn,
            attempts: 0,
            since: std::time::Instant::now(),
        });
        self.pump(out_tx, req_id, thread_id, policy);
    }

    fn send_interrupt(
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

    fn start(
        &mut self,
        out_tx: &mpsc::UnboundedSender<Value>,
        req_id: &mut u64,
        thread_id: &str,
        held: Held,
        policy: &TurnPolicy,
    ) {
        self.turns.sent_turn();
        *req_id += 1;
        self.track(*req_id, Inflight::TurnStart);
        send_turn(out_tx, *req_id, thread_id, &held.text, &held.images, policy);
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
    fn pump(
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
                &held.text,
                &held.images,
            ));
            self.sent_images.extend(held.images.iter().cloned());
            self.track(
                *req_id,
                Inflight::Steer {
                    text: held.text,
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
    fn watchdog(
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
    fn on_response(
        &mut self,
        id: u64,
        value: &Value,
        session_id: &str,
    ) -> Option<Vec<AgentUpdate>> {
        let request = self.inflight.remove(&id)?;
        let Some(err) = value.get("error") else {
            return Some(Vec::new());
        };
        let msg = error_message(Some(err)).unwrap_or_else(|| err.to_string());
        Some(match request {
            Inflight::TurnStart => {
                tracing::warn!(session = %session_id, error = %err, "codex turn/start failed");
                self.turns.start_failed();
                let mut updates = vec![AgentUpdate::Error(format!(
                    "codex turn/start failed: {msg}"
                ))];
                // No turn is running, so nothing will ever send `Idle`.
                if self.turns.active.is_none() {
                    updates.push(AgentUpdate::Idle);
                }
                updates
            }
            Inflight::Steer {
                text,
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
                self.held.push_front(Held {
                    text,
                    images,
                    after_turn,
                    attempts,
                    since,
                });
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
fn steer_mismatch_found(msg: &str) -> Option<String> {
    let rest = msg.split_once("but found `")?.1;
    let found = rest.split_once('`')?.0.trim();
    (!found.is_empty()).then(|| found.to_string())
}

/// `turn/steer`: add input to the RUNNING turn. `expectedTurnId` is a
/// precondition the server checks; a fresh `clientUserMessageId` lets codex
/// tie the echoed user message back to this send.
/// Attached uploads ride as `localImage` items ahead of the text.
fn turn_steer_request_with(
    id: u64,
    thread_id: &str,
    turn_id: &str,
    text: &str,
    images: &[crate::session::images::ImageInput],
) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "method": "turn/steer",
        "params": {
            "threadId": thread_id,
            "expectedTurnId": turn_id,
            "clientUserMessageId": uuid::Uuid::new_v4().to_string(),
            "input": crate::session::images::codex_input(text, images)
        }
    })
}

fn turn_interrupt_request(id: u64, thread_id: &str, turn_id: &str) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "method": "turn/interrupt",
        "params": { "threadId": thread_id, "turnId": turn_id }
    })
}

fn send_turn(
    out_tx: &mpsc::UnboundedSender<Value>,
    id: u64,
    thread_id: &str,
    text: &str,
    images: &[crate::session::images::ImageInput],
    policy: &TurnPolicy,
) {
    let _ = out_tx.send(turn_start_request_with(id, thread_id, text, images, policy));
}

/// Push a `thread/settings/update` for a live model/effort switch. Partial params
/// leave the untouched setting as is; confirmation returns via the
/// `thread/settings/updated` notification.
fn send_model_switch(
    out_tx: &mpsc::UnboundedSender<Value>,
    req_id: &mut u64,
    thread_id: &str,
    switch: &crate::session::ModelSwitch,
    input: &mut TurnInput,
) {
    let mut params = json!({ "threadId": thread_id });
    if let Some(m) = &switch.model {
        params["model"] = json!(m);
    }
    if let Some(e) = &switch.effort {
        params["effort"] = json!(e);
    }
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
fn merge_pending_switch(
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

/// Write one JSON-RPC message as a single newline-delimited line. Used by the
/// stdio-based `list_models` handshake (a throwaway `codex app-server`).
async fn write_msg(stdin: &mut ChildStdin, value: &Value) -> anyhow::Result<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    stdin.write_all(&line).await?;
    stdin.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── Reasoning, compaction and history controls ──────────────────────

    fn reasoning(id: &str, text: &str, complete: bool) -> AgentUpdate {
        AgentUpdate::Reasoning {
            item_id: id.into(),
            text: text.into(),
            complete,
        }
    }

    /// Reasoning summaries stream into one reasoning item per codex item; a
    /// later summary part is a new paragraph; raw reasoning text never
    /// streams. Shapes from the 0.159 protocol (`v2/item.rs`).
    #[test]
    fn reasoning_summary_streams_and_raw_text_does_not() {
        assert_eq!(
            translate(
                "item/reasoning/summaryTextDelta",
                &json!({"threadId":"t","turnId":"u","itemId":"rs_1","delta":"Weighing","summaryIndex":0}),
            ),
            vec![reasoning("rs_1", "Weighing", false)]
        );
        assert!(translate(
            "item/reasoning/summaryPartAdded",
            &json!({"threadId":"t","turnId":"u","itemId":"rs_1","summaryIndex":0}),
        )
        .is_empty());
        assert_eq!(
            translate(
                "item/reasoning/summaryPartAdded",
                &json!({"threadId":"t","turnId":"u","itemId":"rs_1","summaryIndex":1}),
            ),
            vec![reasoning("rs_1", "\n\n", false)]
        );
        assert!(translate(
            "item/reasoning/textDelta",
            &json!({"threadId":"t","turnId":"u","itemId":"rs_1","delta":"raw","contentIndex":0}),
        )
        .is_empty());
    }

    /// The completed `reasoning` item is the whole block (dropped downstream
    /// when deltas already streamed it): summary first, raw content only
    /// when there is no summary, nothing for an empty block.
    #[test]
    fn completed_reasoning_prefers_summary_over_content() {
        let done = |item: Value| translate("item/completed", &json!({ "item": item }));
        assert_eq!(
            done(json!({"type":"reasoning","id":"rs_1","summary":["A","B"],"content":["raw"]})),
            vec![reasoning("rs_1", "A\n\nB", true)]
        );
        assert_eq!(
            done(json!({"type":"reasoning","id":"rs_2","summary":[],"content":["raw"]})),
            vec![reasoning("rs_2", "raw", true)]
        );
        assert!(done(json!({"type":"reasoning","id":"rs_3","summary":[],"content":[]})).is_empty());
        assert!(translate(
            "item/started",
            &json!({"item":{"type":"reasoning","id":"rs_1","summary":[],"content":[]}})
        )
        .is_empty());
    }

    #[test]
    fn context_compaction_item_and_deprecated_notification() {
        assert_eq!(
            translate(
                "item/started",
                &json!({"item":{"type":"contextCompaction","id":"c1"}})
            ),
            vec![AgentUpdate::Compacting(true)]
        );
        let boundary = |legacy| AgentUpdate::Compacted {
            trigger: None,
            pre_tokens: None,
            post_tokens: None,
            legacy,
        };
        assert_eq!(
            translate(
                "item/completed",
                &json!({"item":{"type":"contextCompaction","id":"c1"}})
            ),
            vec![boundary(false)]
        );
        assert_eq!(
            translate("thread/compacted", &json!({"threadId":"t","turnId":"u"})),
            vec![boundary(true)]
        );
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
        h.expect("m1".into(), "again".into());
        h.expect("m2".into(), "again".into());
        h.expect("m3".into(), "again".into());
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
        assert_eq!(h.fork_point("m3"), Ok(json!({"lastTurnId":"t2"})));
    }

    /// Each sent message is placed in the turn codex put it in; the fork
    /// point before a message is the turn before its turn.
    #[test]
    fn history_controls_place_messages_in_turns() {
        let mut h = HistoryControls::default();
        h.expect("m1".into(), "first".into());
        h.expect("m2".into(), "second".into());
        h.expect("m3".into(), "steered".into());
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
        assert_eq!(h.fork_point("m2"), Ok(json!({"lastTurnId":"t1"})));
        assert!(h
            .fork_point("m1")
            .unwrap_err()
            .contains("nothing comes before"));
        assert!(h.fork_point("zz").unwrap_err().contains("unknown"));
    }

    /// `thread/compact/start` and `thread/revert` go out with fresh ids and
    /// resolve on their responses; a confirmed revert forgets the dropped
    /// turns and names the user message to cut the conversation at.
    #[test]
    fn history_controls_compact_and_revert_round_trip() {
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
        let mut req_id = 10;
        let mut h = HistoryControls::default();
        h.expect("m1".into(), "first".into());
        h.expect("m2".into(), "second".into());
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
    fn thread_fork_request_bootstraps_like_a_start() {
        let fork = CodexFork {
            thread: "src".into(),
            last_turn_id: Some("t1".into()),
        };
        let req = thread_fork_request(&fork, "/w", true, true);
        assert_eq!(req["method"], "thread/fork");
        assert_eq!(req["id"], 101, "the id-101 handler captures the new thread");
        assert_eq!(req["params"]["threadId"], "src");
        assert_eq!(req["params"]["lastTurnId"], "t1");
        assert_eq!(req["params"]["cwd"], "/w");
        assert_eq!(
            req["params"]["sandbox"],
            thread_start_request("/w", true, true)["params"]["sandbox"]
        );
        let whole = thread_fork_request(
            &CodexFork {
                thread: "src".into(),
                last_turn_id: None,
            },
            "/w",
            true,
            false,
        );
        assert!(whole["params"].get("lastTurnId").is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stalled_optional_bundled_catalog_is_killed_without_losing_live_models() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::testtmp::dir().join(format!("codex-model-probe-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("fake-codex");
        std::fs::write(
            &bin,
            r#"#!/bin/sh
if [ "$1" = "app-server" ]; then
  read initialize
  read models
  printf '%s\n' '{"id":2,"result":{"data":[{"id":"test","model":"test","displayName":"Test"}]}}'
else
  echo $$ > probe.pid
fi
exec sleep 60
"#,
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let models = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            fetch_models(&bin.to_string_lossy(), &dir.to_string_lossy()),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "test");
        let pid: i32 = std::fs::read_to_string(dir.join("probe.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("timed-out probe must be killed and reaped");
        std::fs::remove_dir_all(dir).unwrap();
    }

    // This subprocess alone becomes a subreaper. Never alter the daemon or the
    // parallel test runner's process adoption policy, and never select live PIDs.
    #[cfg(target_os = "linux")]
    #[test]
    fn direct_child_cleanup_gap_fixture() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "providers::codex::tests::owned_process_fixture_worker",
                "--nocapture",
            ])
            .env("WKS_CODEX_FIXTURE", "baseline")
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn owned_group_cleanup_fixture() {
        for mode in [
            "group",
            "child_exit",
            "unreaped_descendant",
            "driver_child_exit",
            "driver_cleanup_failure",
        ] {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "providers::codex::tests::owned_process_fixture_worker",
                    "--nocapture",
                ])
                .env("WKS_CODEX_FIXTURE", mode)
                .status()
                .unwrap();
            assert!(status.success(), "fixture mode {mode}");
        }
    }

    #[cfg(target_os = "linux")]
    async fn reap_fixture_descendant(pid: i32) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let mut status = 0;
            let result = unsafe { nix::libc::waitpid(pid, &mut status, nix::libc::WNOHANG) };
            if result == pid {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "fixture descendant not reaped"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    #[cfg(target_os = "linux")]
    async fn fake_process_tree() -> (OwnedAppServer, i32) {
        let mut command = Command::new("python3");
        command.args([
            "-c",
            r#"
import os, signal, time
r, w = os.pipe()
pid = os.fork()
if pid == 0:
    os.close(r)
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    os.write(w, b'ready')
    os.close(w)
    while True: time.sleep(60)
os.close(w)
os.read(r, 5)
os.close(r)
signal.signal(signal.SIGTERM, signal.SIG_IGN)
print(pid, flush=True)
while True: time.sleep(60)
"#,
        ]);
        command
            .process_group(0)
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        let mut child =
            OwnedAppServer::spawn(&mut command, &DriverEvidence::new("fixture", 1)).unwrap();
        let mut lines = BufReader::new(child.child.stdout.take().unwrap()).lines();
        let pid = tokio::time::timeout(std::time::Duration::from_secs(5), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .parse()
            .unwrap();
        (child, pid)
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn owned_process_fixture_worker() {
        let Ok(mode) = std::env::var("WKS_CODEX_FIXTURE") else {
            return;
        };
        use nix::{
            libc,
            sys::signal::{kill, Signal},
            unistd::Pid,
        };
        assert_eq!(
            unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) },
            0
        );
        if mode == "driver_child_exit" {
            fake_driver_case("child_exit", DriverExit::ChildExited).await;
            return;
        }
        if mode == "driver_cleanup_failure" {
            fake_driver_case("cleanup_failure", DriverExit::WebsocketClose).await;
            return;
        }
        let (mut child, descendant) = fake_process_tree().await;
        if mode != "baseline" {
            let (mut successor, successor_descendant) = fake_process_tree().await;
            let (mut idle, idle_descendant) = fake_process_tree().await;
            let store = SessionStore::new();
            store.register_managed("fixture", "/fixture", "codex");
            let first = store.claim_generation("fixture");
            let second = store.claim_generation("fixture");
            assert!(second > first);
            if mode == "child_exit" {
                child.child.start_kill().unwrap();
                child.exited().await.unwrap(); // WNOWAIT must keep the group anchor reserved.
            }
            let expected_cleanup = if mode == "unreaped_descendant" {
                // A zombie is still a group member: do not report tree success
                // until the OS/adopting parent actually reaps it.
                let outcome = child.cleanup().await;
                assert_eq!(outcome, CleanupOutcome::GroupStillPresent);
                assert!(outcome.failed());
                reap_fixture_descendant(descendant).await;
                outcome
            } else {
                let reaper = tokio::spawn(reap_fixture_descendant(descendant));
                let outcome = child.cleanup().await;
                reaper.await.unwrap();
                assert_eq!(outcome, CleanupOutcome::GroupGone);
                outcome
            };
            assert_eq!(
                child.cleanup().await,
                expected_cleanup,
                "idempotent cleanup"
            );
            let mut evidence = DriverEvidence::new("fixture", first);
            let conv = ConversationStore::new();
            let mut events = store.subscribe();
            finish_driver(&store, &conv, &mut evidence);
            assert!(
                events.try_recv().is_err(),
                "old generation cannot end successor"
            );
            assert_eq!(store.get("fixture").unwrap().mode, SessionMode::Input);
            assert!(
                !successor.has_exited().unwrap(),
                "successor process must survive"
            );
            assert!(
                !idle.has_exited().unwrap(),
                "healthy idle process must survive"
            );
            for (owner, pid) in [
                (&mut successor, successor_descendant),
                (&mut idle, idle_descendant),
            ] {
                let reaper = tokio::spawn(reap_fixture_descendant(pid));
                assert_eq!(owner.cleanup().await, CleanupOutcome::GroupGone);
                reaper.await.unwrap();
            }
            eprintln!(
                "{mode}: owned child and descendant reaped; successor and idle survived; repeated cleanup harmless"
            );
            return;
        }
        child.child.start_kill().unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), child.child.wait())
            .await
            .unwrap()
            .unwrap();
        child.signal_pending = false; // baseline deliberately released its PID already
        let survived = kill(Pid::from_raw(descendant), None).is_ok();
        // Always clean and reap the exact fixture descendant, even if the proof fails.
        kill(Pid::from_raw(descendant), Signal::SIGKILL).unwrap();
        let mut status = 0;
        assert_eq!(
            unsafe { libc::waitpid(descendant, &mut status, 0) },
            descendant
        );
        assert!(
            survived,
            "direct-child kill must demonstrate the existing descendant gap"
        );
        eprintln!(
            "baseline: direct child reaped; owned descendant survived; fixture descendant then killed and reaped"
        );
    }

    #[cfg(unix)]
    struct FakeAppServer {
        dir: std::path::PathBuf,
        bin: String,
        extras: SpawnExtras,
    }

    #[cfg(unix)]
    impl FakeAppServer {
        fn new(mode: &str) -> Self {
            use std::os::unix::fs::PermissionsExt;
            // Ignored worktree directory, never the real Codex home or /tmp.
            let dir = std::env::current_dir()
                .unwrap()
                .join("target")
                .join(format!("codex-fixture-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let bin = dir.join("fake-codex");
            std::fs::write(&bin, r#"#!/usr/bin/env python3
import base64, hashlib, http.server, json, os, struct, sys, time
mode = os.environ['WKS_FAKE_MODE']
port = int(sys.argv[sys.argv.index('--listen') + 1].rsplit(':', 1)[1])
if mode == 'startup_exit': sys.exit(7)
class Server(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'
    def log_message(self, *args): pass
    def do_GET(self):
        if self.path == '/readyz':
            if mode == 'readiness': time.sleep(30)
            self.send_response(200)
            self.send_header('Content-Length', '0')
            self.end_headers()
            return
        if mode == 'connect':
            self.send_response(403)
            self.send_header('Content-Length', '0')
            self.end_headers()
            return
        key = self.headers['Sec-WebSocket-Key']
        digest = hashlib.sha1((key + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').encode()).digest()
        self.send_response(101)
        self.send_header('Upgrade', 'websocket')
        self.send_header('Connection', 'Upgrade')
        self.send_header('Sec-WebSocket-Accept', base64.b64encode(digest).decode())
        self.end_headers()
        def send(value):
            body = json.dumps(value).encode()
            length = bytes([len(body)]) if len(body) < 126 else b'\x7e' + struct.pack('!H', len(body))
            self.connection.sendall(b'\x81' + length + body)
        def recv():
            head = self.rfile.read(2)
            if len(head) < 2: return None
            size = head[1] & 0x7f
            if size == 126: size = struct.unpack('!H', self.rfile.read(2))[0]
            elif size == 127: size = struct.unpack('!Q', self.rfile.read(8))[0]
            mask = self.rfile.read(4) if head[1] & 0x80 else b'\0\0\0\0'
            data = bytearray(self.rfile.read(size))
            for i in range(size): data[i] ^= mask[i % 4]
            if head[0] & 0x0f == 8: return None
            return data.decode() if head[0] & 0x0f == 1 else ''
        if mode == 'steer_turn':
            # Steering, a blocking question, and delivery "now" — the
            # turn/steer precondition is checked like the real app-server.
            send({'id': 2, 'result': {}})
            log = open(os.environ['WKS_FAKE_DIR'] + '/requests', 'a')
            n = 0
            active = None
            while True:
                text = recv()
                if text is None: return
                for line in text.split('\n'):
                    if not line.strip(): continue
                    msg = json.loads(line)
                    log.write(line + '\n'); log.flush()
                    method = msg.get('method')
                    if method == 'turn/start':
                        n += 1
                        active = {'id': 'turn-%d' % n, 'items': [], 'status': 'inProgress'}
                        send({'id': msg['id'], 'result': {'turn': active}})
                        send({'method': 'turn/started', 'params': {'threadId': 'fixture-thread', 'turn': active}})
                        if n == 1:
                            send({'id': 900, 'method': 'item/tool/requestUserInput', 'params': {
                                'threadId': 'fixture-thread', 'turnId': active['id'], 'itemId': 'q', 'isBlocking': True,
                                'questions': [{'id': 'pick', 'header': 'Pick', 'question': 'Which?', 'isOther': False,
                                               'isSecret': False, 'options': [{'label': 'A', 'description': ''}, {'label': 'B', 'description': ''}]}]}})
                    elif method == 'turn/steer':
                        p = msg.get('params') or {}
                        if active and p.get('expectedTurnId') == active['id']:
                            send({'id': msg['id'], 'result': {'turnId': active['id']}})
                        else:
                            send({'id': msg['id'], 'error': {'code': -32600, 'message': 'no active turn to steer'}})
                    elif method == 'turn/interrupt':
                        send({'id': msg['id'], 'result': {}})
                        send({'method': 'turn/completed', 'params': {'threadId': 'fixture-thread', 'turn': dict(active, status='interrupted')}})
                        active = None
                    elif msg.get('id') == 900 and 'result' in msg:
                        send({'method': 'serverRequest/resolved', 'params': {'threadId': 'fixture-thread', 'requestId': 900}})
        if mode in ('interrupt_turn', 'interrupt_held'):
            # Codex 0.159's TurnInterruptParams require threadId AND turnId;
            # anything else is refused exactly like the real app-server.
            send({'id': 2, 'result': {}})
            log = open(os.environ['WKS_FAKE_DIR'] + '/requests', 'a')
            turn = {'id': 'turn-7', 'items': [], 'status': 'inProgress'}
            while True:
                text = recv()
                if text is None: return
                for line in text.split('\n'):
                    if not line.strip(): continue
                    msg = json.loads(line)
                    log.write(line + '\n'); log.flush()
                    method = msg.get('method')
                    if method == 'turn/start':
                        if mode == 'interrupt_turn':
                            send({'id': msg['id'], 'result': {'turn': turn}})
                        else:
                            # The turn's id arrives late: the test interrupts
                            # inside this gap, so the driver has to hold it.
                            send({'id': msg['id'], 'result': {}})
                            time.sleep(.6)
                        send({'method': 'turn/started', 'params': {'threadId': 'fixture-thread', 'turn': turn}})
                    elif method == 'turn/interrupt':
                        params = msg.get('params') or {}
                        if params.get('threadId') != 'fixture-thread' or params.get('turnId') != 'turn-7':
                            send({'id': msg['id'], 'error': {'code': -32602, 'message': 'Invalid request: missing field `turnId`'}})
                            continue
                        send({'id': msg['id'], 'result': {}})
                        send({'method': 'turn/completed', 'params': {'threadId': 'fixture-thread', 'turn': dict(turn, status='interrupted')}})
        # Resume id is preseeded by the test: no real thread sidecar is written.
        send({'id': 2, 'result': {}})
        send({'method': 'turn/started', 'params': {}})
        send({'method': 'thread/started', 'params': {'thread': {'id': 'child', 'parentThreadId': 'fixture-thread'}}})
        send({'method': 'item/completed', 'params': {'item': {'id': 'activity', 'type': 'subAgentActivity', 'agentThreadId': 'child', 'kind': 'completed'}}})
        send({'method': 'turn/completed', 'params': {'turn': {'status': 'completed'}}})
        # Give the client's writer time to drain handshake traffic so the
        # close/error fixture tests the read arm, not a competing write failure.
        time.sleep(.15)
        if mode in ('child_exit', 'cleanup_failure'):
            pid = os.fork()
            if pid == 0:
                while True: time.sleep(60)
            with open(os.environ['WKS_FAKE_DIR'] + '/descendant', 'w') as f: f.write(str(pid))
            if mode == 'child_exit': os._exit(7)
        if mode in ('close', 'cleanup_failure'): self.connection.sendall(b'\x88\x00'); time.sleep(30)
        if mode == 'read_error': self.connection.sendall(b'\x83\x00'); time.sleep(30)
        while True:
            if not self.connection.recv(4096): return
http.server.HTTPServer(('127.0.0.1', port), Server).serve_forever()
"#).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
            let mut extras = SpawnExtras::default();
            extras.env.insert("WKS_FAKE_MODE".into(), mode.into());
            extras
                .env
                .insert("WKS_FAKE_DIR".into(), dir.to_string_lossy().into_owned());
            Self {
                dir,
                bin: bin.to_string_lossy().into_owned(),
                extras,
            }
        }
    }

    #[cfg(unix)]
    impl Drop for FakeAppServer {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fake_appserver_startup_reasons_and_cleanup() {
        for (mode, reason) in [
            ("startup_exit", DriverExit::ChildExited),
            ("readiness", DriverExit::ReadinessFailed),
            ("connect", DriverExit::ConnectFailed),
            ("missing", DriverExit::SpawnFailed),
        ] {
            let fake = FakeAppServer::new(mode);
            let mut evidence = DriverEvidence::new("startup-fixture", 42);
            let bin = if mode == "missing" {
                "/no-such-codex-fixture"
            } else {
                &fake.bin
            };
            let result = start_appserver(
                "startup-fixture",
                fake.dir.to_str().unwrap(),
                bin,
                &Facade::default(),
                None,
                &fake.extras,
                &mut evidence,
            )
            .await;
            assert!(result.is_err(), "{mode}");
            assert_eq!(evidence.reason, reason, "{mode}");
            assert_eq!(
                evidence.cleanup,
                if mode == "missing" {
                    CleanupOutcome::NotSpawned
                } else {
                    CleanupOutcome::GroupGone
                }
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fake_appserver_driver_reasons_idle_and_single_end() {
        for (mode, expected) in [
            ("close", DriverExit::WebsocketClose),
            ("read_error", DriverExit::WebsocketReadFailed),
            ("input", DriverExit::InputClosed),
            ("decision", DriverExit::DecisionClosed),
            ("interrupt", DriverExit::InterruptClosed),
            ("model", DriverExit::ModelClosed),
            ("successor", DriverExit::InputClosed),
        ] {
            fake_driver_case(mode, expected).await;
        }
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

    /// End to end through `run_session`: a blocking `requestUserInput` is
    /// answered through the store's `/answer` route, a send during the turn
    /// steers it (never a second `turn/start`), and a `delivery: "now"` send
    /// interrupts the turn and becomes the next one.
    #[cfg(unix)]
    #[tokio::test]
    async fn codex_turn_steers_answers_questions_and_delivers_now() {
        let fake = FakeAppServer::new("steer_turn");
        let log = fake.dir.join("requests");
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let sid = "steer-fixture";
        store.register_managed(sid, fake.dir.to_str().unwrap(), "codex");
        let generation = store.claim_generation(sid);
        let (task_store, task_conv) = (store.clone(), conv.clone());
        let dir = fake.dir.to_str().unwrap().to_owned();
        let (bin, extras) = (fake.bin.clone(), fake.extras.clone());
        let task = tokio::spawn(async move {
            let mut evidence = DriverEvidence::new(sid, generation);
            let _ = run_session(
                &task_store,
                &task_conv,
                sid,
                &dir,
                None,
                None,
                None,
                &bin,
                false,
                true,
                Some("fixture-thread".into()),
                None,
                &Facade::default(),
                &extras,
                &mut evidence,
            )
            .await;
        });
        let sent = || -> Vec<Value> {
            std::fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .collect()
        };
        let calls = |method: &str| -> Vec<Value> {
            sent()
                .into_iter()
                .filter(|v| v["method"] == method)
                .collect()
        };
        async fn until(mut done: impl FnMut() -> bool) -> bool {
            for _ in 0..500 {
                if done() {
                    return true;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            done()
        }
        assert!(
            until(|| matches!(
                store.submit_message(sid, "first".into()),
                crate::session::store::MessageOutcome::Sent
            ))
            .await
        );
        assert!(until(|| store.get(sid).unwrap().mode == SessionMode::Question).await);
        assert!(store.submit_managed_answer(
            sid,
            ManagedAnswer {
                option: None,
                text: None,
                answers: Some(vec!["2".into()]),
                answer_kinds: None,
                request_id: None,
            },
        ));
        assert!(until(|| sent().iter().any(|v| v["id"] == json!(900))).await);
        let reply = sent().into_iter().find(|v| v["id"] == json!(900)).unwrap();
        assert_eq!(
            reply["result"],
            json!({ "answers": { "pick": { "answers": ["B"] } } })
        );
        assert!(until(|| store.get(sid).unwrap().mode == SessionMode::Responding).await);

        store.submit_message(sid, "also this".into());
        assert!(until(|| !calls("turn/steer").is_empty()).await);
        let steer = &calls("turn/steer")[0];
        assert_eq!(steer["params"]["expectedTurnId"], "turn-1");
        assert_eq!(steer["params"]["input"][0]["text"], "also this");
        assert_eq!(calls("turn/start").len(), 1, "a steer, not a second turn");

        store.submit_message_with(sid, "now!".into(), Delivery::Now);
        assert!(until(|| calls("turn/start").len() == 2).await);
        assert_eq!(calls("turn/interrupt")[0]["params"]["turnId"], "turn-1");
        assert_eq!(calls("turn/start")[1]["params"]["input"][0]["text"], "now!");
        // Every message landed in the conversation, in order.
        let users: Vec<String> = conv
            .snapshot(sid)
            .unwrap()
            .1
            .into_iter()
            .filter_map(|i| match i {
                ConversationItem::UserMessage { text, .. } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(users, ["first", "also this", "now!"]);
        store.terminate_managed(sid);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(8), task).await;
    }

    /// Stop on a running Codex turn reaches the app-server as a
    /// `turn/interrupt` naming the turn, and the turn actually ends. The fake
    /// refuses a request without `turnId`, as Codex 0.159 does.
    #[cfg(unix)]
    #[tokio::test]
    async fn interrupt_stops_the_running_codex_turn() {
        for mode in ["interrupt_turn", "interrupt_held"] {
            let fake = FakeAppServer::new(mode);
            let log = fake.dir.join("requests");
            let store = SessionStore::new();
            let conv = ConversationStore::new();
            let sid = "interrupt-fixture";
            store.register_managed(sid, fake.dir.to_str().unwrap(), "codex");
            let generation = store.claim_generation(sid);
            let (task_store, task_conv) = (store.clone(), conv.clone());
            let dir = fake.dir.to_str().unwrap().to_owned();
            let (bin, extras) = (fake.bin.clone(), fake.extras.clone());
            let task = tokio::spawn(async move {
                let mut evidence = DriverEvidence::new(sid, generation);
                let _ = run_session(
                    &task_store,
                    &task_conv,
                    sid,
                    &dir,
                    None,
                    None,
                    None,
                    &bin,
                    false,
                    true,
                    Some("fixture-thread".into()),
                    None,
                    &Facade::default(),
                    &extras,
                    &mut evidence,
                )
                .await;
            });
            let requests = || std::fs::read_to_string(&log).unwrap_or_default();
            // Sendable once the driver registers its channels.
            let mut sent = false;
            for _ in 0..500 {
                if matches!(
                    store.submit_message(sid, "long task".into()),
                    crate::session::store::MessageOutcome::Sent
                ) {
                    sent = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert!(sent, "{mode}: message accepted");
            let started_turn = || requests().contains("\"turn/start\"");
            for _ in 0..500 {
                if started_turn() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert!(started_turn(), "{mode}: turn/start sent");
            if mode == "interrupt_turn" {
                for _ in 0..500 {
                    if store.get(sid).unwrap().mode == SessionMode::Responding {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }
            assert!(store.interrupt_managed(sid), "{mode}: interrupt routed");
            for _ in 0..500 {
                if requests().contains("\"turn/interrupt\"")
                    && store.get(sid).unwrap().mode == SessionMode::Input
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let sent: Vec<Value> = requests()
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .filter(|v| v["method"] == "turn/interrupt")
                .collect();
            assert_eq!(sent.len(), 1, "{mode}: one interrupt, {sent:?}");
            assert_eq!(
                sent[0]["params"],
                json!({"threadId":"fixture-thread","turnId":"turn-7"}),
                "{mode}"
            );
            assert_eq!(
                store.get(sid).unwrap().mode,
                SessionMode::Input,
                "{mode}: the interrupted turn ended"
            );
            store.terminate_managed(sid);
            let _ = tokio::time::timeout(std::time::Duration::from_secs(8), task).await;
        }
    }

    #[cfg(unix)]
    async fn fake_driver_case(mode: &str, expected: DriverExit) {
        let fake = FakeAppServer::new(mode);
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let sid = "driver-fixture";
        store.register_managed(sid, fake.dir.to_str().unwrap(), "codex");
        let generation = store.claim_generation(sid);
        let mut events = store.subscribe();
        let task_store = store.clone();
        let task_conv = conv.clone();
        #[cfg(target_os = "linux")]
        let descendant_path = fake.dir.join("descendant");
        let task = tokio::spawn(async move {
            let mut evidence = DriverEvidence::new(sid, generation);
            let result = run_session(
                &task_store,
                &task_conv,
                sid,
                fake.dir.to_str().unwrap(),
                None,
                None,
                None,
                &fake.bin,
                false,
                true,
                Some("fixture-thread".into()),
                None,
                &Facade::default(),
                &fake.extras,
                &mut evidence,
            )
            .await;
            finish_driver(&task_store, &task_conv, &mut evidence);
            (result, evidence)
        });
        #[cfg(target_os = "linux")]
        let reaper = if matches!(mode, "child_exit" | "cleanup_failure") {
            let path = descendant_path;
            let delayed = mode == "cleanup_failure";
            Some(tokio::spawn(async move {
                let pid = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    loop {
                        if let Ok(raw) = std::fs::read_to_string(&path) {
                            if let Ok(pid) = raw.parse::<i32>() {
                                break pid;
                            }
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                })
                .await
                .unwrap();
                if delayed {
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                }
                reap_fixture_descendant(pid).await;
            }))
        } else {
            None
        };
        if matches!(
            mode,
            "input" | "decision" | "interrupt" | "model" | "successor"
        ) {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let state = store.get(sid).unwrap();
                    if state.mode == SessionMode::Input
                        && state
                            .subagents
                            .iter()
                            .any(|s| s.status == SubagentStatus::Complete)
                    {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("fake completion notifications applied");
            assert!(
                !task.is_finished(),
                "turn and child completion keep app-server idle"
            );
            while let Ok(event) = events.try_recv() {
                assert_ne!(
                    event.event, "SessionEnd",
                    "completion is not root termination"
                );
            }
            // Replace ONE sender; the old receiver must report precisely
            // that channel. Retain successor senders in the store.
            if mode == "successor" {
                store.claim_generation(sid);
                store.register_managed(sid, "/fixture-successor", "codex");
            }
            match mode {
                "input" | "successor" => {
                    let (tx, _rx) = mpsc::unbounded_channel();
                    store.register_managed_input(sid, tx);
                }
                "decision" => {
                    let (tx, _rx) = mpsc::unbounded_channel();
                    store.register_managed_decision(sid, tx);
                }
                "interrupt" => {
                    let (tx, _rx) = mpsc::unbounded_channel();
                    store.register_managed_interrupt(sid, tx);
                }
                "model" => {
                    let (tx, _rx) = mpsc::unbounded_channel();
                    store.register_managed_model_switch(sid, tx);
                }
                _ => unreachable!(),
            }
        }
        let (result, evidence) = tokio::time::timeout(std::time::Duration::from_secs(8), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(evidence.reason, expected, "{mode}");
        if mode == "child_exit" {
            assert_eq!(evidence.exit_status.unwrap().code(), Some(7));
        }
        assert_eq!(evidence.session, sid);
        assert_eq!(evidence.generation, generation);
        assert!(evidence.pid.is_some());
        #[cfg(target_os = "linux")]
        if let Some(reaper) = reaper {
            reaper.await.unwrap();
        }
        assert_eq!(
            evidence.cleanup,
            if mode == "cleanup_failure" {
                CleanupOutcome::GroupStillPresent
            } else {
                CleanupOutcome::GroupGone
            }
        );
        assert_eq!(
            result.is_err(),
            matches!(mode, "read_error" | "cleanup_failure" | "child_exit")
        );
        assert_eq!(
            evidence.records,
            ["appserver_started", "appserver_terminal", "driver_terminal"]
        );
        assert!(!store.deregister_managed(sid, generation));
        let mut ends = 0;
        while let Ok(event) = events.try_recv() {
            if event.event == "SessionEnd" {
                ends += 1;
            }
        }
        assert_eq!(
            ends,
            usize::from(mode != "successor"),
            "owned end only for {mode}"
        );
        if mode == "successor" {
            assert_eq!(store.get(sid).unwrap().mode, SessionMode::Input);
            assert!(store.is_managed(sid));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn superseded_startup_cleans_its_child_before_registering_channels() {
        let fake = FakeAppServer::new("idle");
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let sid = "superseded-startup";
        store.register_managed(sid, "/fixture", "codex");
        let first = store.claim_generation(sid);
        let second = store.claim_generation(sid);
        let (tx, mut rx) = mpsc::unbounded_channel();
        store.register_managed_input(sid, tx);
        conv.push(
            sid,
            vec![ConversationItem::AssistantText {
                text: "successor".into(),
                timestamp: None,
            }],
        );
        let mut events = store.subscribe();
        let mut evidence = DriverEvidence::new(sid, first);
        run_session(
            &store,
            &conv,
            sid,
            fake.dir.to_str().unwrap(),
            None,
            None,
            None,
            &fake.bin,
            false,
            true,
            Some("fixture-thread".into()),
            None,
            &Facade::default(),
            &fake.extras,
            &mut evidence,
        )
        .await
        .unwrap();
        finish_driver(&store, &conv, &mut evidence);
        assert_eq!(evidence.reason, DriverExit::Superseded);
        assert_eq!(evidence.cleanup, CleanupOutcome::GroupGone);
        assert!(store.owns_generation(sid, second));
        assert!(events.try_recv().is_err());
        store.submit_message(sid, "successor message".into());
        assert_eq!(rx.try_recv().unwrap(), "successor message");
        assert!(
            conv.snapshot(sid).is_some(),
            "successor conversation survives"
        );
        assert_eq!(
            evidence.records,
            ["appserver_started", "appserver_terminal", "driver_terminal"]
        );
    }

    // Supersede at the old check/registration boundary, after app-server
    // startup (or failure), rather than before run_session even starts.
    #[cfg(unix)]
    #[tokio::test]
    async fn generation_registration_race_preserves_successor() {
        for (fallback, headless) in [(false, true), (false, false), (true, true), (true, false)] {
            let fake = FakeAppServer::new("idle");
            let store = SessionStore::new();
            let conv = ConversationStore::new();
            let sid = "registration-race";
            let first = store.claim_generation_with(sid, |_| {
                store.register_managed(sid, "/fixture", "codex");
                1
            });
            let (tx, mut rx) = mpsc::unbounded_channel();
            let (dtx, mut drx) = mpsc::unbounded_channel();
            let (mtx, mut mrx) = mpsc::unbounded_channel();
            let (itx, mut irx) = mpsc::unbounded_channel();
            let yolo = Arc::new(AtomicBool::new(false));
            let successor_pty = super::super::spawn_attach_pty(
                &store,
                sid,
                &["/bin/sleep".into(), "60".into()],
                "/",
                &Default::default(),
            )
            .unwrap();
            let hook_store = store.clone();
            let hook_conv = conv.clone();
            let hook_yolo = yolo.clone();
            let hook_pty = successor_pty.clone();
            let mut evidence = DriverEvidence::new(sid, first);
            evidence.registration_hook = Some(Box::new(move || {
                assert!(
                    hook_store.owns_generation(sid, first),
                    "old precheck passes"
                );
                hook_store.claim_generation_with(sid, |_| {
                    hook_store.register_managed(sid, "/successor", "codex");
                    hook_store.set_transport(sid, crate::session::state::Transport::Stream);
                    hook_store.register_managed_input(sid, tx);
                    hook_store.register_managed_decision(sid, dtx);
                    hook_store.register_managed_model_switch(sid, mtx);
                    hook_store.register_managed_interrupt(sid, itx);
                    hook_store.register_managed_yolo(sid, hook_yolo, false);
                    hook_store.register_pty(sid, hook_pty);
                    hook_conv.push(
                        sid,
                        vec![ConversationItem::AssistantText {
                            text: "successor history".into(),
                            timestamp: None,
                        }],
                    );
                });
            }));
            let mut events = store.subscribe();
            run_session(
                &store,
                &conv,
                sid,
                fake.dir.to_str().unwrap(),
                None,
                None,
                None,
                if fallback {
                    "/missing-codex-fixture"
                } else {
                    &fake.bin
                },
                false,
                headless,
                Some("fixture-thread".into()),
                None,
                &Facade::default(),
                &fake.extras,
                &mut evidence,
            )
            .await
            .unwrap();
            assert!(
                evidence.registration_hook.is_none(),
                "race boundary exercised"
            );
            finish_driver(&store, &conv, &mut evidence);
            finish_driver(&store, &conv, &mut evidence);
            assert_eq!(
                evidence.cleanup,
                if fallback {
                    CleanupOutcome::NotSpawned
                } else {
                    CleanupOutcome::GroupGone
                }
            );
            assert_eq!(store.get(sid).unwrap().mode, SessionMode::Input);
            assert_eq!(
                store.get(sid).unwrap().transport,
                crate::session::state::Transport::Stream
            );
            assert!(Arc::ptr_eq(&store.pty_handle(sid).unwrap(), &successor_pty));
            assert!(store.wrapper(sid).is_some());
            assert!(
                !pty::has_exited(&successor_pty),
                "old cleanup spares successor PTY"
            );
            store.submit_message(sid, "successor input".into());
            assert_eq!(rx.try_recv().unwrap(), "successor input");
            assert!(store.submit_managed_decision(sid, true));
            assert!(drx.try_recv().unwrap().approve);
            store
                .set_managed_model(
                    sid,
                    crate::session::ModelSwitch {
                        model: Some("fixture-model".into()),
                        effort: None,
                    },
                )
                .unwrap();
            assert_eq!(
                mrx.try_recv().unwrap().model.as_deref(),
                Some("fixture-model")
            );
            assert!(store.interrupt_managed(sid));
            irx.try_recv().unwrap();
            store.set_managed_permission_mode(sid, "yolo").unwrap();
            assert!(yolo.load(Ordering::Relaxed));
            assert_eq!(
                conv.snapshot(sid).unwrap().1.len(),
                1,
                "no stale notice/history deletion"
            );
            while let Ok(event) = events.try_recv() {
                assert_ne!(event.event, "SessionEnd");
            }
            let _ = pty::signal_child(&successor_pty, Signal::Sigkill);
            store.reap_pty_owned(sid, &successor_pty);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn generation_owned_fallback_still_registers_and_ends_once() {
        let store = SessionStore::new();
        let conv = ConversationStore::new();
        let sid = "owned-fallback";
        store.register_managed(sid, "/", "codex");
        store.set_transport(sid, crate::session::state::Transport::Stream);
        let generation = store.claim_generation(sid);
        let mut evidence = DriverEvidence::new(sid, generation);
        let mut events = store.subscribe();
        // The fixture executable exits normally even with Codex config args.
        run_rollout_fallback(
            &store,
            &conv,
            sid,
            "/",
            None,
            None,
            None,
            "/bin/true",
            false,
            &Facade::default(),
            &SpawnExtras::default(),
            None,
            Vec::new(),
            true,
            &mut evidence,
        )
        .await
        .unwrap();
        assert_eq!(evidence.reason, DriverExit::TuiExited);
        assert_eq!(
            store.get(sid).unwrap().transport,
            crate::session::state::Transport::Pty
        );
        assert!(store.is_managed(sid));
        assert!(store.wrapper(sid).is_some());
        assert_eq!(conv.snapshot(sid).unwrap().1.len(), 1);
        finish_driver(&store, &conv, &mut evidence);
        finish_driver(&store, &conv, &mut evidence);
        let mut ends = 0;
        while let Ok(event) = events.try_recv() {
            ends += usize::from(event.event == "SessionEnd");
        }
        assert_eq!(ends, 1);
    }

    #[tokio::test]
    async fn websocket_writer_failure_is_observable_without_a_read_event() {
        let sink = futures_util::sink::unfold((), |(), _message: Message| async {
            Err::<(), _>(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "fixture",
            ))
        });
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(json!({"method": "initialize"})).unwrap();
        let reason = write_rpc(Box::pin(sink), rx).await;
        assert_eq!(reason, DriverExit::WebsocketWriteFailed);
        // Retaining the producer proves a write failure alone wakes the owner.
        assert!(tx.is_closed());

        let sink = futures_util::sink::drain::<Message>();
        let (tx, rx) = mpsc::unbounded_channel();
        drop(tx);
        assert_eq!(write_rpc(sink, rx).await, DriverExit::OutboundClosed);
    }

    // ── Headless bypass: sandbox + approval policy on the wire ──────────────
    //
    // The bug these pin: `skipPermissions` on the headless (stream) transport
    // used to be pure adapter-side auto-accept of `requestApproval`, so a
    // "full access" worker still ran inside codex's own sandbox — fatal in a
    // fresh ship worktree, which is never in the user's trusted-projects list.
    // Field names/values verified against codex 0.149's generated JSON schema
    // (`v2/ThreadStartParams.json`, `v2/ThreadResumeParams.json`,
    // `v2/TurnStartParams.json`).

    fn policy_for(headless: bool, yolo: bool) -> TurnPolicy {
        TurnPolicy::new(headless, Arc::new(AtomicBool::new(yolo)))
    }

    // ── Live probe against a real `codex app-server` ───────────────────────
    //
    // `#[ignore]`d: it needs the codex CLI, network and an authenticated
    // account, so it never runs in CI. Run it by hand when touching the
    // sandbox/approval wire:
    //
    //   CODEX_BIN=$(which codex) cargo test -p claudemon --lib \
    //     codex_headless_bypass_really_escapes_the_sandbox -- --ignored --nocapture
    //
    // It drives the EXACT request builders the driver uses — not a re-typed
    // copy — creates a thread in a fresh directory that is NOT in the user's
    // codex trusted-projects list, and asks the agent to write a file there.
    // Under codex's default sandbox for an untrusted cwd that write is denied;
    // it succeeds only if the bypass genuinely reached the app-server.

    async fn live_probe(bin: &str, dir: &std::path::Path, yolo: bool) -> anyhow::Result<bool> {
        let port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        let ws_url = format!("ws://127.0.0.1:{port}");
        let mut child = Command::new(bin)
            .arg("app-server")
            .arg("--listen")
            .arg(&ws_url)
            .current_dir(dir)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        wait_ready(&format!("http://127.0.0.1:{port}")).await?;
        let (ws, _) = connect_async(&ws_url).await?;
        let (mut w, mut r) = ws.split();

        async fn send(
            w: &mut futures_util::stream::SplitSink<CodexWs, Message>,
            v: Value,
        ) -> anyhow::Result<()> {
            w.send(Message::Text(v.to_string())).await?;
            Ok(())
        }
        send(
            &mut w,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "clientInfo": { "name": "workspacer-test", "version": "0" } } }),
        )
        .await?;
        let cwd = dir.to_string_lossy().to_string();
        send(&mut w, thread_start_request(&cwd, true, yolo)).await?;

        let mut thread: Option<String> = None;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(180);
        let target = dir.join("wks-sandbox-probe.txt");
        while tokio::time::Instant::now() < deadline {
            let Ok(Some(Ok(Message::Text(t)))) =
                tokio::time::timeout(std::time::Duration::from_secs(30), r.next()).await
            else {
                break;
            };
            for line in t.split('\n').map(str::trim).filter(|l| !l.is_empty()) {
                let Ok(v) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                eprintln!("<< {}", &line[..line.len().min(280)]);
                if v.get("id").and_then(Value::as_u64) == Some(101) {
                    assert!(
                        v.get("error").is_none(),
                        "the app-server REJECTED our thread/start params: {v}"
                    );
                    let tid = thread_id_of(v.get("result")).expect("thread id");
                    thread = Some(tid.clone());
                    let policy = policy_for(true, yolo);
                    send(
                        &mut w,
                        turn_start_request(
                            3,
                            &tid,
                            "Write the single word `ok` into ./wks-sandbox-probe.txt in the \
                         current directory, then reply DONE. Do not ask any questions.",
                            &policy,
                        ),
                    )
                    .await?;
                }
                // Non-bypassed control: an approval request means the sandbox is
                // in force. Deny it and stop — that IS the expected outcome.
                if v.get("method")
                    .and_then(Value::as_str)
                    .is_some_and(|m| m.ends_with("/requestApproval"))
                {
                    let id = v.get("id").cloned().unwrap_or(Value::Null);
                    send(
                        &mut w,
                        json!({ "jsonrpc": "2.0", "id": id,
                        "result": { "decision": "denied" } }),
                    )
                    .await?;
                }
                if v.get("method")
                    .and_then(Value::as_str)
                    .is_some_and(|m| m == "turn/completed" || m == "turn/failed")
                    && thread.is_some()
                {
                    let _ = child.start_kill();
                    return Ok(target.exists());
                }
            }
        }
        let _ = child.start_kill();
        Ok(target.exists())
    }

    #[tokio::test]
    #[ignore = "needs the codex CLI, network and an authenticated account"]
    async fn codex_headless_bypass_really_escapes_the_sandbox() {
        let bin = std::env::var("CODEX_BIN").unwrap_or_else(|_| "codex".into());
        let root = std::env::temp_dir().join(format!("wks-codex-probe-{}", uuid::Uuid::new_v4()));
        let bypassed = root.join("bypassed");
        let control = root.join("control");
        std::fs::create_dir_all(&bypassed).unwrap();
        std::fs::create_dir_all(&control).unwrap();

        let got = live_probe(&bin, &bypassed, true)
            .await
            .expect("bypassed probe");
        let ctl = live_probe(&bin, &control, false)
            .await
            .expect("control probe");
        let _ = std::fs::remove_dir_all(&root);

        assert!(
            got,
            "BYPASSED headless session could not write in an untrusted cwd"
        );
        assert!(
            !ctl,
            "CONTROL (non-bypassed) session wrote without approval — \
            the sandbox was already off, so this probe proves nothing"
        );
    }

    // ── Rollout fallback keeps the facade, and says so ─────────────────────
    //
    // The bug these pin: `run_rollout_fallback` took no `facade` at all, so a
    // session that degraded here came up *working* but with no workspacer MCP
    // tools, no role instructions and no `wks-result` contract — silently. From
    // the dispatching manager's side that reads as a worker that ignored its
    // result schema.

    #[test]
    fn the_fallback_tui_registers_the_facade_mcp_server() {
        let facade = Facade {
            mcp_url: Some("http://127.0.0.1:9/mcp?t=tok".into()),
            instructions: None,
        };
        let argv = fallback_tui_argv(
            "codex",
            Some("gpt-5.5"),
            None,
            Some(1_000_000),
            true,
            "s1",
            &facade,
            &[],
        );
        assert!(
            argv.iter()
                .any(|a| a == "mcp_servers.workspacer.url=\"http://127.0.0.1:9/mcp?t=tok\""),
            "facade MCP server missing from the fallback TUI argv: {argv:?}"
        );
        // …and the rest of what the app-server path applies.
        assert!(argv.contains(&"--dangerously-bypass-approvals-and-sandbox".to_string()));
        assert!(argv.iter().any(|a| a == "model=\"gpt-5.5\""));
        assert!(argv.iter().any(|a| a == "model_context_window=1000000"));
    }

    #[test]
    fn every_codex_process_shape_uses_the_same_context_config_override() {
        // start_appserver, fallback_tui_argv and spawn_codex_tui all extend
        // this exact argv builder. Mutating/removing the config key breaks this
        // assertion and therefore guards every actual Codex consumer.
        assert_eq!(
            codex_override_args(Some("gpt-5.5"), Some("high"), Some(1_000_000)),
            vec![
                "-c",
                "model=\"gpt-5.5\"",
                "-c",
                "model_reasoning_effort=\"high\"",
                "-c",
                "model_context_window=1000000",
            ]
        );
    }

    #[test]
    fn a_facade_less_session_registers_no_workspacer_server() {
        let argv = fallback_tui_argv(
            "codex",
            None,
            None,
            None,
            false,
            "s1",
            &Facade::default(),
            &[],
        );
        assert!(!argv
            .iter()
            .any(|a| a.starts_with("mcp_servers.workspacer.url")));
        assert_eq!(argv[0], "codex");
    }

    /// The `wks-result` contract rides the role instructions, and the role
    /// instructions ride the FIRST prompt — once, never twice.
    #[test]
    fn role_instructions_ride_the_first_prompt_only() {
        let mut pending = Some("ROLE BRIEF".to_string());
        assert_eq!(
            with_instructions(&mut pending, "do the thing".into()),
            "ROLE BRIEF\n\ndo the thing"
        );
        assert_eq!(with_instructions(&mut pending, "next".into()), "next");
    }

    #[test]
    fn a_session_with_no_role_brief_sends_the_prompt_untouched() {
        assert_eq!(with_instructions(&mut None, "hi".into()), "hi");
    }

    #[test]
    fn headless_bypassed_thread_start_carries_the_sandbox_and_approval_override() {
        let req = thread_start_request("/tmp/wt", true, true);
        assert_eq!(req["method"], "thread/start");
        assert_eq!(req["params"]["cwd"], "/tmp/wt");
        assert_eq!(req["params"]["sandbox"], "danger-full-access");
        assert_eq!(req["params"]["approvalPolicy"], "never");
    }

    #[test]
    fn headless_unbypassed_thread_start_sends_neither_param() {
        let req = thread_start_request("/tmp/wt", true, false);
        // Byte-for-byte what we sent before the bypass existed: codex keeps
        // whatever its own config resolves for this cwd.
        assert_eq!(req["params"], json!({ "cwd": "/tmp/wt" }));
    }

    #[test]
    fn hybrid_thread_start_is_untouched_even_when_bypassed() {
        // Hybrid's bypass is real at the source (the thread-owning TUI carries
        // `--dangerously-bypass-approvals-and-sandbox`); ours must not intrude.
        assert_eq!(
            thread_start_request("/tmp/wt", false, true)["params"],
            json!({ "cwd": "/tmp/wt" })
        );
    }

    /// The resume path skips `thread/start` entirely — without this a resumed
    /// bypassed worker silently comes back sandboxed.
    #[test]
    fn headless_bypassed_thread_resume_carries_the_same_override() {
        let req = thread_resume_request("th_1", true, true);
        assert_eq!(req["method"], "thread/resume");
        assert_eq!(req["params"]["threadId"], "th_1");
        assert_eq!(req["params"]["sandbox"], "danger-full-access");
        assert_eq!(req["params"]["approvalPolicy"], "never");
    }

    #[test]
    fn headless_unbypassed_thread_resume_sends_neither_param() {
        assert_eq!(
            thread_resume_request("th_1", true, false)["params"],
            json!({ "threadId": "th_1" })
        );
    }

    #[test]
    fn headless_bypassed_turns_carry_the_sandbox_policy() {
        let req = turn_start_request(7, "th_1", "go", &policy_for(true, true));
        assert_eq!(req["method"], "turn/start");
        assert_eq!(req["params"]["input"][0]["text"], "go");
        assert_eq!(
            req["params"]["sandboxPolicy"],
            json!({ "type": "dangerFullAccess" })
        );
        assert_eq!(req["params"]["approvalPolicy"], "never");
    }

    #[test]
    fn unbypassed_turns_carry_no_sandbox_or_approval_params() {
        for p in [
            policy_for(true, false),
            policy_for(false, false),
            policy_for(false, true),
        ] {
            let req = turn_start_request(7, "th_1", "go", &p);
            assert!(req["params"].get("sandboxPolicy").is_none());
            assert!(req["params"].get("approvalPolicy").is_none());
        }
    }

    /// A live `/permission-mode` flip must move the REAL sandbox with the
    /// adapter's auto-accept — both directions — or the UI lies about what the
    /// session can do.
    #[test]
    fn live_permission_mode_flip_moves_the_sandbox_too() {
        let live = Arc::new(AtomicBool::new(true));
        let p = TurnPolicy::new(true, live.clone());
        assert_eq!(
            turn_start_request(1, "th", "a", &p)["params"]["sandboxPolicy"],
            json!({ "type": "dangerFullAccess" })
        );

        // yolo → ask: re-tighten explicitly, rather than leaving the thread at
        // danger-full-access while the UI reports "ask".
        live.store(false, Ordering::SeqCst);
        let req = turn_start_request(2, "th", "b", &p);
        assert_eq!(
            req["params"]["sandboxPolicy"],
            json!({ "type": "workspaceWrite" })
        );
        assert_eq!(req["params"]["approvalPolicy"], "on-request");

        // …and back again.
        live.store(true, Ordering::SeqCst);
        assert_eq!(
            turn_start_request(3, "th", "c", &p)["params"]["approvalPolicy"],
            "never"
        );
    }

    /// A session spawned WITHOUT the grant stays on codex's defaults until the
    /// grant actually arrives — we never widen it on our own, and we never
    /// tighten it either (which would be a behaviour change of its own).
    #[test]
    fn a_never_bypassed_session_is_never_stamped() {
        let live = Arc::new(AtomicBool::new(false));
        let p = TurnPolicy::new(true, live.clone());
        assert_eq!(
            turn_start_request(1, "th", "a", &p)["params"],
            json!({ "threadId": "th", "input": [ { "type": "text", "text": "a" } ] })
        );

        // Granted live: now — and only now — we own the posture, in both
        // directions, because we can no longer restore the unknown default.
        live.store(true, Ordering::SeqCst);
        assert_eq!(
            turn_start_request(2, "th", "b", &p)["params"]["sandboxPolicy"],
            json!({ "type": "dangerFullAccess" })
        );
        live.store(false, Ordering::SeqCst);
        assert_eq!(
            turn_start_request(3, "th", "c", &p)["params"]["sandboxPolicy"],
            json!({ "type": "workspaceWrite" })
        );
    }

    #[test]
    fn model_info_preserves_model_specific_effort_ids() {
        let row = json!({
            "model": "gpt-5.5",
            "displayName": "GPT-5.5",
            "isDefault": true,
            "defaultReasoningEffort": "xhigh",
            "supportedReasoningEfforts": [
                { "reasoningEffort": "low", "description": "Fast" },
                { "reasoningEffort": "medium", "description": "Balanced" },
                { "reasoningEffort": "high", "description": "Deep" },
                { "reasoningEffort": "xhigh", "description": "Extra deep" }
            ]
        });

        assert_eq!(
            model_info_from_value(&row),
            Some(ModelInfo {
                id: "gpt-5.5".into(),
                label: "GPT-5.5".into(),
                default: true,
                effort_levels: vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()],
                default_effort: Some("xhigh".into()),
                default_context_window: None,
                max_context_window: None,
                effective_context_window_percent: None,
            })
        );
    }

    /// The default level is per model, not per CLI — verified against the
    /// installed binary, which reports 'medium' for gpt-5.6-sol and 'xhigh' for
    /// gpt-5.5. A row that omits it leaves the composer's "Default" row unnamed
    /// rather than guessing a level.
    #[test]
    fn model_info_default_effort_is_absent_when_the_row_omits_it() {
        let row = json!({ "model": "m", "displayName": "M" });
        assert_eq!(model_info_from_value(&row).unwrap().default_effort, None);
    }

    #[test]
    fn turn_started_is_busy() {
        assert_eq!(
            translate("turn/started", &json!({})),
            vec![AgentUpdate::Busy]
        );
    }

    #[test]
    fn turn_completed_is_idle() {
        assert_eq!(
            translate("turn/completed", &json!({})),
            vec![AgentUpdate::Idle]
        );
    }

    // REGRESSION. A turn the API rejected ends on `turn/completed` with
    // `turn.status: "failed"` and a `turn.error.message` — this build's
    // app-server has no `turn/failed` notification at all. Translating that to
    // a bare `Idle` threw the reason away, and the operator saw a codex
    // session that opened, produced no assistant turn and ended: exactly what
    // "the initial message never reached it" looks like, for a message that
    // was in fact delivered verbatim. This is the REAL payload, from the
    // rollout of the reproduction probe.
    #[test]
    fn a_failed_turn_on_turn_completed_surfaces_the_error() {
        let p = json!({
            "threadId": "01a0395f",
            "turn": {
                "id": "01a0395f-e9fd",
                "items": [],
                "status": "failed",
                "error": {
                    "message": "The 'opus[1m]' model is not supported when using Codex with a ChatGPT account.",
                    "codexErrorInfo": "other"
                }
            }
        });
        assert_eq!(
            translate("turn/completed", &p),
            vec![
                AgentUpdate::Error(
                    "The 'opus[1m]' model is not supported when using Codex with a ChatGPT account."
                        .into()
                ),
                AgentUpdate::Idle
            ]
        );
    }

    // A failed turn with no message attached still says something — silence is
    // the failure mode being fixed.
    #[test]
    fn a_failed_turn_with_no_message_still_reports_a_failure() {
        let p = json!({ "turn": { "id": "t", "items": [], "status": "failed" } });
        assert_eq!(
            translate("turn/completed", &p),
            vec![AgentUpdate::Error("turn failed".into()), AgentUpdate::Idle]
        );
    }

    // The ordinary paths stay quiet: a normal completion and an interrupt are
    // not errors, and must not start showing a ⚠️ item.
    #[test]
    fn a_completed_or_interrupted_turn_reports_no_error() {
        for status in ["completed", "interrupted"] {
            let p = json!({ "turn": { "id": "t", "items": [], "status": status } });
            assert_eq!(
                translate("turn/completed", &p),
                vec![AgentUpdate::Idle],
                "status {status} must not surface an error"
            );
        }
    }

    // The out-of-band `error` notification: terminal ones surface, retryable
    // ones stay quiet, and neither ends the turn (`turn/completed` does).
    #[test]
    fn a_terminal_error_notification_surfaces_without_ending_the_turn() {
        let p = json!({
            "threadId": "t", "turnId": "u", "willRetry": false,
            "error": { "message": "stream disconnected" }
        });
        assert_eq!(
            translate("error", &p),
            vec![AgentUpdate::Error("stream disconnected".into())]
        );
    }

    #[test]
    fn a_retryable_error_notification_is_not_surfaced() {
        let p = json!({
            "threadId": "t", "turnId": "u", "willRetry": true,
            "error": { "message": "transient" }
        });
        assert_eq!(translate("error", &p), vec![]);
    }

    #[test]
    fn turn_failed_is_error_then_idle() {
        let p = json!({ "error": { "message": "nope" } });
        assert_eq!(
            translate("turn/failed", &p),
            vec![AgentUpdate::Error("nope".into()), AgentUpdate::Idle]
        );
    }

    #[test]
    fn agent_message_delta_is_assistant_text() {
        let p = json!({ "delta": "hi there" });
        assert_eq!(
            translate("item/agentMessage/delta", &p),
            vec![AgentUpdate::AssistantText("hi there".into())]
        );
    }

    #[test]
    fn command_execution_item_started_is_tool_use() {
        let p = json!({ "item": { "type": "commandExecution", "id": "i1", "command": ["bash", "-c", "ls"] } });
        assert_eq!(
            translate("item/started", &p),
            vec![AgentUpdate::ToolUse {
                id: "i1".into(),
                name: "shell".into(),
                input: json!({ "command": ["bash", "-c", "ls"] }),
            }]
        );
    }

    #[test]
    fn item_completed_emits_tool_result_not_a_second_tool_use() {
        let p = json!({ "item": { "type": "commandExecution", "id": "i1", "command": "ls",
            "status": "completed", "aggregatedOutput": "a.txt\nb.txt\n", "exitCode": 0 } });
        assert_eq!(
            translate("item/completed", &p),
            vec![AgentUpdate::ToolResult {
                tool_use_id: "i1".into(),
                content: "a.txt\nb.txt\n".into(),
                is_error: false,
            }]
        );
    }

    #[test]
    fn completed_command_with_nonzero_exit_is_error() {
        let p = json!({ "item": { "type": "commandExecution", "id": "i2", "command": "false",
            "status": "failed", "exitCode": 1 } });
        assert_eq!(
            translate("item/completed", &p),
            vec![AgentUpdate::ToolResult {
                tool_use_id: "i2".into(),
                content: "exit code 1".into(),
                is_error: true,
            }]
        );
    }

    #[test]
    fn file_change_started_carries_paths_and_diff() {
        // Modern `FileChangeThreadItem`: no top-level path — the files live in
        // `changes: [{ path, kind, diff }]`.
        let p = json!({ "item": { "type": "fileChange", "id": "i3", "status": "inProgress",
            "changes": [
                { "path": "src/a.rs", "kind": "update", "diff": "@@ -1 +1 @@\n-old\n+new" },
                { "path": "src/b.rs", "kind": "add", "diff": "@@ -0,0 +1 @@\n+hello" }
            ] } });
        let updates = translate("item/started", &p);
        assert_eq!(updates.len(), 1);
        match &updates[0] {
            AgentUpdate::ToolUse { id, name, input } => {
                assert_eq!(id, "i3");
                assert_eq!(name, "apply_patch");
                assert_eq!(input["path"], "src/a.rs");
                let diff = input["diff"].as_str().unwrap();
                assert!(diff.contains("-old") && diff.contains("+hello"));
                assert_eq!(input["changes"].as_array().unwrap().len(), 2);
            }
            other => panic!("expected ToolUse, got {other:?}"),
        }
    }

    #[test]
    fn file_change_completed_summarizes_files_and_flags_decline() {
        let changes = json!([
            { "path": "src/a.rs", "kind": "update", "diff": "@@\n+x" },
            { "path": "src/b.rs", "kind": "add", "diff": "@@\n+y" }
        ]);
        let ok = json!({ "item": { "type": "fileChange", "id": "i4", "status": "completed",
            "changes": changes } });
        assert_eq!(
            translate("item/completed", &ok),
            vec![AgentUpdate::ToolResult {
                tool_use_id: "i4".into(),
                content: "Success. Updated the following files:\nM src/a.rs\nA src/b.rs".into(),
                is_error: false,
            }]
        );
        let declined = json!({ "item": { "type": "fileChange", "id": "i5", "status": "declined",
            "changes": changes } });
        match &translate("item/completed", &declined)[0] {
            AgentUpdate::ToolResult { is_error, .. } => assert!(is_error),
            other => panic!("expected ToolResult, got {other:?}"),
        }
    }

    #[test]
    fn mcp_tool_call_completed_maps_result_text_and_error() {
        let ok = json!({ "item": { "type": "mcpToolCall", "id": "m1", "status": "completed",
            "server": "workspacer", "tool": "list_agents", "arguments": {},
            "result": { "content": [ { "type": "text", "text": "3 agents" } ] } } });
        assert_eq!(
            translate("item/completed", &ok),
            vec![AgentUpdate::ToolResult {
                tool_use_id: "m1".into(),
                content: "3 agents".into(),
                is_error: false,
            }]
        );
        let err = json!({ "item": { "type": "mcpToolCall", "id": "m2", "status": "failed",
            "server": "workspacer", "tool": "list_agents", "arguments": {},
            "error": { "message": "server unavailable" } } });
        assert_eq!(
            translate("item/completed", &err),
            vec![AgentUpdate::ToolResult {
                tool_use_id: "m2".into(),
                content: "server unavailable".into(),
                is_error: true,
            }]
        );
    }

    #[test]
    fn web_search_completed_emits_empty_result() {
        let p = json!({ "item": { "type": "webSearch", "id": "w1", "query": "rust patterns" } });
        assert_eq!(
            translate("item/completed", &p),
            vec![AgentUpdate::ToolResult {
                tool_use_id: "w1".into(),
                content: String::new(),
                is_error: false,
            }]
        );
    }

    #[test]
    fn legacy_flat_usage_keeps_billing_totals_but_has_no_context_numerator() {
        let p = json!({ "usage": { "input_tokens": 230000, "output_tokens": 200, "cached_input_tokens": 50,
            "total_tokens": 230250, "model_context_window": 272000 } });
        assert_eq!(
            translate("thread/tokenUsage/updated", &p),
            vec![AgentUpdate::Usage {
                model: None,
                input_tokens: Some(230000),
                output_tokens: Some(200),
                cached_input_tokens: Some(50),
                cost_usd: None,
                // The flat counters are cumulative session billing totals.
                context_tokens: None,
                context_window: Some(272000),
            }]
        );
    }

    #[test]
    fn cumulative_codex_contract_never_publishes_context_health() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../contracts/context-health-cases.json"
        ))
        .unwrap();
        assert_eq!(
            fixture["vocabulary"]["blocks"]["cumulativeCodex"]["loaders"],
            json!([
                "services/claudemon/src/providers/codex.rs::cumulativeCodex",
                "apps/desktop/src/main/services/thresholdWatch.test.ts::cumulativeCodex",
                "services/hub-rs/src/services/thresholds.rs::shared_context_contract_does_not_launder_cumulative_usage"
            ]),
            "every active Rust/TypeScript cumulativeCodex consumer must stay declared"
        );
        let cases = fixture["cumulativeCodex"]
            .as_array()
            .expect("cumulativeCodex case block");
        assert_eq!(cases.len(), 1, "one laundering regression case");
        let c = &cases[0];
        let input = c["inputTokens"].as_u64().unwrap();
        let output = c["outputTokens"].as_u64().unwrap();
        let window = c["windowTokens"].as_u64().unwrap();
        let threshold = c["thresholdPct"].as_f64().unwrap();
        assert!(input as f64 / window as f64 * 100.0 > threshold);

        let updates = translate(
            "thread/tokenUsage/updated",
            &json!({ "usage": {
                "input_tokens": input,
                "output_tokens": output,
                "model_context_window": window
            }}),
        );
        let store = SessionStore::new();
        store.register_managed("cumulative", "/tmp", "codex");
        let conv = ConversationStore::new();
        let mut mode = SessionMode::Input;
        let mut acc = UsageAcc::new();
        apply_updates(&store, &conv, "cumulative", updates, &mut mode, &mut acc);
        let line = store.get("cumulative").unwrap().status_line.unwrap();
        assert_eq!(line.total_input_tokens, Some(input));
        assert_eq!(line.total_output_tokens, Some(output));
        assert_eq!(line.context_window_size, Some(window));
        assert_eq!(
            line.context_usage_state,
            Some(crate::session::state::ContextUsageState::WaitingForRuntimeUsage)
        );
        assert!(
            line.context_health.is_none(),
            "restoring the legacy fallback would create an >80% false health sample"
        );
    }

    #[test]
    fn legacy_flat_usage_cannot_cross_a_model_epoch_until_a_fresh_pair_arrives() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../contracts/context-health-cases.json"
        ))
        .unwrap();
        let c = &fixture["cumulativeCodex"][0];
        let input = c["inputTokens"].as_u64().unwrap();
        let output = c["outputTokens"].as_u64().unwrap();
        let window = c["windowTokens"].as_u64().unwrap();
        let legacy = json!({ "usage": {
            "input_tokens": input,
            "output_tokens": output,
            "model_context_window": window
        }});
        let modern = json!({ "tokenUsage": {
            "total": { "inputTokens": input, "outputTokens": output },
            "last": { "inputTokens": input },
            "modelContextWindow": window
        }});

        let store = SessionStore::new();
        store.register_managed("epoch", "/tmp", "codex");
        let conv = ConversationStore::new();
        let mut mode = SessionMode::Input;
        let mut acc = UsageAcc::new();

        apply_updates(
            &store,
            &conv,
            "epoch",
            translate("thread/tokenUsage/updated", &legacy),
            &mut mode,
            &mut acc,
        );
        let waiting = store.get("epoch").unwrap().status_line.unwrap();
        assert!(waiting.context_health.is_none());
        assert_eq!(
            waiting.context_usage_state,
            Some(crate::session::state::ContextUsageState::WaitingForRuntimeUsage)
        );

        // Establish the exact pre-switch 180000/200000 pair that the old flat
        // fallback manufactured, then cross a model boundary.
        apply_updates(
            &store,
            &conv,
            "epoch",
            translate("thread/tokenUsage/updated", &modern),
            &mut mode,
            &mut acc,
        );
        assert_eq!(
            store
                .get("epoch")
                .unwrap()
                .status_line
                .unwrap()
                .context_health
                .unwrap()
                .used_tokens,
            input
        );
        let selection =
            crate::session::windows::normalize_persisted_model_selection("gpt-5.5-codex").unwrap();
        store.accept_requested_model_selection("epoch", &selection);
        let successor_epoch = store.get("epoch").unwrap().context_telemetry_epoch;

        // Model-only app-server ticks exercise the real UsageAcc publication
        // path. Its cached predecessor sample must not reappear even after the
        // bounded selection fence has fully expired.
        let settings = json!({ "threadSettings": { "model": "other-model" } });
        for _ in 0..7 {
            apply_updates(
                &store,
                &conv,
                "epoch",
                translate("thread/settings/updated", &settings),
                &mut mode,
                &mut acc,
            );
            let line = store.get("epoch").unwrap().status_line.unwrap();
            assert!(line.context_health.is_none());
            assert!(line.context_used_pct.is_none());
            assert!(line.context_window_size.is_none());
            assert_eq!(
                line.context_usage_state,
                Some(crate::session::state::ContextUsageState::WaitingForRuntimeUsage),
            );
        }

        // The real legacy flat frame remains cumulative-only and explicitly
        // waiting. Only a new runtime-confirmed last/window pair may publish in
        // the successor epoch.
        apply_updates(
            &store,
            &conv,
            "epoch",
            translate("thread/tokenUsage/updated", &legacy),
            &mut mode,
            &mut acc,
        );
        let still_waiting = store.get("epoch").unwrap().status_line.unwrap();
        assert!(still_waiting.context_health.is_none());
        assert!(still_waiting.context_used_pct.is_none());
        assert!(still_waiting.context_window_size.is_none());
        assert_eq!(
            still_waiting.context_usage_state,
            Some(crate::session::state::ContextUsageState::WaitingForRuntimeUsage),
        );
        apply_updates(
            &store,
            &conv,
            "epoch",
            translate("thread/tokenUsage/updated", &modern),
            &mut mode,
            &mut acc,
        );
        let fresh_line = store.get("epoch").unwrap().status_line.unwrap();
        assert_eq!(fresh_line.context_used_pct, Some(90.0));
        assert_eq!(fresh_line.context_window_size, Some(window));
        assert!(fresh_line.context_usage_state.is_none());
        let fresh = fresh_line.context_health.unwrap();
        assert_eq!(fresh.epoch, successor_epoch);
        assert_eq!(fresh.used_tokens, input);
    }

    #[test]
    fn token_usage_thread_shape_uses_last_for_context() {
        // Modern `ThreadTokenUsage` wire: cumulative `total`, per-request
        // `last`. Tokens readout = total; context occupancy = last's INPUT
        // side (the cumulative total pinned the meter at 100%; last's
        // totalTokens counted output + reasoning, which don't carry forward).
        let p = json!({ "threadId": "t1", "tokenUsage": {
            "total": { "totalTokens": 4443142, "inputTokens": 4402946, "cachedInputTokens": 3733376,
                       "outputTokens": 40196, "reasoningOutputTokens": 17792 },
            "last": { "totalTokens": 132552, "inputTokens": 132153, "cachedInputTokens": 130432,
                      "outputTokens": 399, "reasoningOutputTokens": 99 },
            "modelContextWindow": 258400 } });
        assert_eq!(
            translate("thread/tokenUsage/updated", &p),
            vec![
                AgentUpdate::Usage {
                    model: None,
                    input_tokens: Some(4402946),
                    output_tokens: Some(40196),
                    cached_input_tokens: Some(3733376),
                    cost_usd: None,
                    context_tokens: Some(132153),
                    context_window: Some(258400),
                },
                AgentUpdate::ApiRequest {
                    at_ms: None,
                    message_id: None,
                    ttl_seconds: None,
                    context_tokens: 132153,
                    model: None,
                }
            ]
        );
    }

    /// The notification echoes the whole settings block, so it confirms both
    /// fields — including an effort change made in Codex's own TUI, which is the
    /// only way we'd ever hear about that one.
    #[test]
    fn thread_settings_updated_yields_effort_and_model() {
        let p = json!({ "threadId": "t1", "threadSettings": { "model": "gpt-5.5-codex", "effort": "high" } });
        assert_eq!(
            translate("thread/settings/updated", &p),
            vec![
                AgentUpdate::Effort("high".into()),
                AgentUpdate::Usage {
                    model: Some("gpt-5.5-codex".into()),
                    input_tokens: None,
                    output_tokens: None,
                    cached_input_tokens: None,
                    cost_usd: None,
                    context_tokens: None,
                    context_window: None,
                }
            ]
        );
    }

    #[test]
    fn thread_settings_updated_with_only_effort_yields_only_effort() {
        let p = json!({ "threadId": "t1", "threadSettings": { "effort": "xhigh" } });
        assert_eq!(
            translate("thread/settings/updated", &p),
            vec![AgentUpdate::Effort("xhigh".into())]
        );
    }

    #[test]
    fn account_rate_limits_map_to_windows() {
        let p = json!({ "rateLimits": {
            "primary": { "usedPercent": 19.0, "windowDurationMins": 300, "resetsAt": 1783121345 },
            "secondary": { "usedPercent": 3.0, "windowDurationMins": 10080, "resetsAt": 1783708145 } } });
        assert_eq!(
            translate("account/rateLimits/updated", &p),
            vec![AgentUpdate::RateLimits {
                five_hour_pct: Some(19.0),
                five_hour_resets_at: Some(1783121345),
                // Codex reports each window's own length; it rides through so
                // clients can say "5 hours" rather than assume the slot's name.
                five_hour_window_minutes: Some(300),
                seven_day_pct: Some(3.0),
                seven_day_resets_at: Some(1783708145),
                seven_day_window_minutes: Some(10_080),
                monthly_pct: None,
                monthly_resets_at: None,
                monthly_window_minutes: None,
            }]
        );
    }

    #[test]
    fn command_approval_request_is_pending_with_joined_argv() {
        let p = json!({ "command": ["rm", "-rf", "build"] });
        assert_eq!(
            translate("item/commandExecution/requestApproval", &p),
            vec![AgentUpdate::PermissionPending {
                id: None,
                tool: Some("command".into()),
                summary: Some("rm -rf build".into()),
                raw: p.clone(),
            }]
        );
    }

    #[test]
    fn file_change_approval_request_is_pending_with_path() {
        let p = json!({ "path": "src/main.rs" });
        assert_eq!(
            translate("item/fileChange/requestApproval", &p),
            vec![AgentUpdate::PermissionPending {
                id: None,
                tool: Some("file change".into()),
                summary: Some("src/main.rs".into()),
                raw: p.clone(),
            }]
        );
    }

    #[test]
    fn todo_list_item_yields_plan_on_started_and_completed() {
        use crate::session::state::PlanStatus;
        let p = json!({ "item": { "type": "todoList", "id": "i1", "items": [
            { "text": "explore", "status": "completed" },
            { "text": "implement", "status": "in_progress" },
            { "text": "verify", "completed": false }
        ]}});
        for method in ["item/started", "item/completed"] {
            let updates = translate(method, &p);
            assert_eq!(updates.len(), 1, "{method} yields exactly one plan update");
            match &updates[0] {
                AgentUpdate::Plan(plan) => {
                    assert_eq!(plan.steps.len(), 3);
                    assert_eq!(plan.steps[0].content, "explore");
                    assert_eq!(plan.steps[0].status, PlanStatus::Completed);
                    assert_eq!(plan.steps[1].status, PlanStatus::InProgress);
                    // boolean `completed: false` maps to Pending.
                    assert_eq!(plan.steps[2].status, PlanStatus::Pending);
                }
                other => panic!("expected Plan, got {other:?}"),
            }
        }
    }

    #[test]
    fn plan_item_with_step_status_shape_yields_plan() {
        use crate::session::state::PlanStatus;
        // The `update_plan`-style shape (`plan: [{ step, status }]`) surfaced as
        // a `plan` item.
        let p = json!({ "item": { "type": "plan", "plan": [
            { "step": "do the thing", "status": "pending" }
        ]}});
        let updates = translate("item/started", &p);
        assert_eq!(
            updates,
            vec![AgentUpdate::Plan(crate::session::state::Plan {
                steps: vec![crate::session::state::PlanStep {
                    content: "do the thing".into(),
                    status: PlanStatus::Pending,
                    active_form: None,
                }],
                updated_at: None,
            })]
        );
    }

    #[test]
    fn turn_plan_updated_yields_plan_with_camelcase_status() {
        use crate::session::state::PlanStatus;
        let p = json!({
            "threadId": "thread-1",
            "turnId": "turn-1",
            "explanation": null,
            "plan": [
                { "step": "inspect schema", "status": "completed" },
                { "step": "wire updates", "status": "inProgress" },
                { "step": "run tests", "status": "pending" }
            ]
        });
        let updates = translate("turn/plan/updated", &p);
        assert_eq!(updates.len(), 1);
        match &updates[0] {
            AgentUpdate::Plan(plan) => {
                assert_eq!(plan.steps.len(), 3);
                assert_eq!(plan.steps[0].content, "inspect schema");
                assert_eq!(plan.steps[0].status, PlanStatus::Completed);
                assert_eq!(plan.steps[1].content, "wire updates");
                assert_eq!(plan.steps[1].status, PlanStatus::InProgress);
                assert_eq!(plan.steps[2].content, "run tests");
                assert_eq!(plan.steps[2].status, PlanStatus::Pending);
            }
            other => panic!("expected Plan, got {other:?}"),
        }
    }

    #[test]
    fn collab_spawn_agent_keeps_requested_model_off_subagent_row() {
        let p = json!({ "item": {
            "type": "collabAgentToolCall",
            "id": "call-1",
            "tool": "spawnAgent",
            "status": "inProgress",
            "senderThreadId": "parent",
            "receiverThreadIds": ["child-1"],
            "agentsStates": {},
            "prompt": "inspect the project",
            "model": "gpt-5.5-codex"
        }});
        let updates = translate("item/started", &p);
        assert_eq!(updates.len(), 2);
        assert_eq!(
            updates[0],
            AgentUpdate::Subagent(crate::session::state::SubagentUpdate {
                id: "child-1".into(),
                agent_type: Some("codex".into()),
                status: crate::session::state::SubagentStatus::Running,
                description: Some("inspect the project".into()),
                tool_use_id: Some("call-1".into()),
                model: None,
                last_tool_name: Some("spawnAgent".into()),
                last_tool_summary: None,
            })
        );
        match &updates[1] {
            AgentUpdate::ToolUse { id, name, input } => {
                assert_eq!(id, "call-1");
                assert_eq!(name, "Agent");
                assert_eq!(input["prompt"], "inspect the project");
                assert_eq!(input["receiverThreadIds"][0], "child-1");
            }
            other => panic!("expected ToolUse, got {other:?}"),
        }
    }

    #[test]
    fn child_thread_started_yields_its_configured_model() {
        let p = json!({ "thread": {
            "id": "child-1",
            "parentThreadId": "parent-1",
            "agentRole": "reviewer",
            "name": "Review the change",
            "model": "gpt-5.5-codex"
        }});
        assert_eq!(
            translate("thread/started", &p),
            vec![AgentUpdate::Subagent(
                crate::session::state::SubagentUpdate {
                    id: "child-1".into(),
                    agent_type: Some("reviewer".into()),
                    status: crate::session::state::SubagentStatus::Running,
                    description: Some("Review the change".into()),
                    tool_use_id: None,
                    model: Some("gpt-5.5-codex".into()),
                    last_tool_name: None,
                    last_tool_summary: None,
                }
            )]
        );
    }

    #[test]
    fn subagent_activity_completed_closes_row() {
        let p = json!({ "item": {
            "type": "subAgentActivity",
            "id": "activity-1",
            "agentPath": "/home/user/.codex/agents/reviewer.md",
            "agentThreadId": "child-1",
            "kind": "completed"
        }});
        assert_eq!(
            translate("item/completed", &p),
            vec![AgentUpdate::Subagent(
                crate::session::state::SubagentUpdate {
                    id: "child-1".into(),
                    agent_type: Some("reviewer".into()),
                    status: crate::session::state::SubagentStatus::Complete,
                    description: Some("/home/user/.codex/agents/reviewer.md".into()),
                    tool_use_id: None,
                    model: None,
                    last_tool_name: Some("subagent completed".into()),
                    last_tool_summary: None,
                }
            )]
        );
    }

    #[test]
    fn unknown_method_is_ignored() {
        assert!(translate("session/whatever", &json!({ "x": 1 })).is_empty());
        assert!(translate(
            "item/reasoning/summaryTextDelta",
            &json!({ "delta": "thinking" })
        )
        .is_empty());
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

    #[test]
    fn pending_switch_is_flushed_once_subscribed() {
        use crate::session::ModelSwitch;
        // Emulate the queue-and-apply path: a switch stashed before join is sent
        // as a thread/settings/update the moment we subscribe.
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
        let mut pending: Option<ModelSwitch> = Some(ModelSwitch {
            model: Some("gpt-5.5-codex".into()),
            effort: Some("high".into()),
        });
        let mut req_id: u64 = 5;
        let thread_id = Some("t1".to_string());
        if let (Some(sw), Some(tid)) = (pending.take(), thread_id.as_deref()) {
            send_model_switch(&tx, &mut req_id, tid, &sw, &mut TurnInput::default());
        }
        assert!(pending.is_none());
        let sent = rx
            .try_recv()
            .expect("a settings update should have been queued");
        assert_eq!(sent["method"], "thread/settings/update");
        assert_eq!(sent["id"], json!(6));
        assert_eq!(sent["params"]["threadId"], "t1");
        assert_eq!(sent["params"]["model"], "gpt-5.5-codex");
        assert_eq!(sent["params"]["effort"], "high");
    }

    /// The store's pending approval summary, for asserting which card is shown.
    fn pending_summary(store: &SessionStore, session_id: &str) -> Option<String> {
        match store.get(session_id).unwrap().pending() {
            Some(Pending::Approval { summary, .. }) => summary.clone(),
            _ => None,
        }
    }

    #[test]
    fn headless_thread_start_response_bootstraps_and_flushes_prompts() {
        let store = SessionStore::new();
        store.register_managed("s", "/w", "codex");
        let conv = ConversationStore::new();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
        let mut thread_id: Option<String> = None;
        let mut subscribed = false;
        // A prompt sent before the thread existed must flush on bootstrap.
        let mut pending_prompts = vec!["hello".to_string()];
        let mut req_id = 2u64;
        let mut cur_mode = SessionMode::Input;
        let mut acc = UsageAcc::new();
        let policy = policy_for(true, false);
        let mut pending_approvals = ServerRequests::default();
        let mut input = TurnInput::default();
        let mut pending_switch = None;

        handle_message(
            &json!({ "jsonrpc": "2.0", "id": 101, "result": { "thread": { "id": "th-9" } } }),
            &store,
            &conv,
            "s",
            &out_tx,
            &mut thread_id,
            &mut subscribed,
            &mut pending_prompts,
            &mut req_id,
            &mut cur_mode,
            &mut acc,
            &policy,
            &mut pending_approvals,
            &mut input,
            &mut pending_switch,
            true,
        );
        assert_eq!(thread_id.as_deref(), Some("th-9"));
        assert!(subscribed);
        assert!(pending_prompts.is_empty());
        let sent = out_rx.try_recv().expect("flushed turn/start");
        assert_eq!(sent["method"], "turn/start");
        assert_eq!(sent["params"]["threadId"], "th-9");
        assert_eq!(sent["params"]["input"][0]["text"], "hello");
    }

    #[test]
    fn skill_roots_request_is_sent_only_when_the_launcher_supplied_roots() {
        assert!(skill_roots_request(&[]).is_none());
        let sent = skill_roots_request(&["/h/.workspacer/agent-skills/v/workspacer/skills".into()])
            .expect("roots produce a request");
        assert_eq!(sent["method"], "skills/extraRoots/set");
        assert_eq!(sent["id"], SKILL_ROOTS_RPC_ID);
        assert_eq!(
            sent["params"]["extraRoots"],
            json!(["/h/.workspacer/agent-skills/v/workspacer/skills"])
        );
    }

    #[test]
    fn skills_list_response_fills_the_composer_menu_and_nothing_else() {
        use crate::session::slash_commands::CODEX_SKILLS_RPC_ID;
        let store = SessionStore::new();
        store.register_managed("s", "/w", "codex");
        let conv = ConversationStore::new();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
        let mut thread_id: Option<String> = None;
        let mut subscribed = false;
        let mut pending_prompts = Vec::new();
        let mut req_id = 2u64;
        let mut cur_mode = SessionMode::Input;
        let mut acc = UsageAcc::new();
        let policy = policy_for(false, false);
        let mut requests = ServerRequests::default();
        let mut input = TurnInput::default();
        let mut pending_switch = None;
        input.skills_asked = 2;
        let stale = json!({ "jsonrpc": "2.0", "id": format!("{CODEX_SKILLS_RPC_ID}-1"),
            "result": { "data": [ { "cwd": "/w", "errors": [], "skills": [
                { "name": "old", "description": "stale", "enabled": true } ] } ] } });
        let reply = json!({ "jsonrpc": "2.0", "id": format!("{CODEX_SKILLS_RPC_ID}-2"), "result": { "data": [
            { "cwd": "/w", "errors": [], "skills": [
                { "name": "review-pr", "description": "Review a PR", "enabled": true }
            ] }
        ] } });
        // A `skills/changed` notification asks again, reloading.
        let changed = json!({ "jsonrpc": "2.0", "method": "skills/changed", "params": {} });
        for message in [&changed, &reply, &stale] {
            handle_message(
                message,
                &store,
                &conv,
                "s",
                &out_tx,
                &mut thread_id,
                &mut subscribed,
                &mut pending_prompts,
                &mut req_id,
                &mut cur_mode,
                &mut acc,
                &policy,
                &mut requests,
                &mut input,
                &mut pending_switch,
                false,
            );
        }
        assert!(thread_id.is_none());
        let ask = out_rx.try_recv().unwrap();
        assert_eq!(ask["method"], "skills/list");
        assert_eq!(ask["params"]["forceReload"], true);
        assert_eq!(input.skills_asked, 3);
        assert!(out_rx.try_recv().is_err());
        // The answer to ask 2 arrived after ask 3 went out: stale too, so
        // only a fresh answer would change the menu. Feed ask 3's answer.
        assert!(store.get("s").unwrap().slash_commands.is_empty());
        let mut fresh = reply.clone();
        fresh["id"] = json!(format!("{CODEX_SKILLS_RPC_ID}-3"));
        handle_message(
            &fresh,
            &store,
            &conv,
            "s",
            &out_tx,
            &mut thread_id,
            &mut subscribed,
            &mut pending_prompts,
            &mut req_id,
            &mut cur_mode,
            &mut acc,
            &policy,
            &mut requests,
            &mut input,
            &mut pending_switch,
            false,
        );
        let commands = store.get("s").unwrap().slash_commands;
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].insert, "$review-pr");
    }

    #[test]
    fn skill_roots_response_is_consumed_without_touching_thread_discovery() {
        // A hybrid session discovers its TUI thread from the first response that
        // carries `result.data`; the skill-roots reply must never be mistaken
        // for it, whether it succeeds or (older Codex) fails.
        for reply in [
            json!({ "jsonrpc": "2.0", "id": SKILL_ROOTS_RPC_ID, "result": { "data": ["th-x"] } }),
            json!({ "jsonrpc": "2.0", "id": SKILL_ROOTS_RPC_ID,
                    "error": { "code": -32601, "message": "method not found" } }),
        ] {
            let store = SessionStore::new();
            store.register_managed("s", "/w", "codex");
            let conv = ConversationStore::new();
            let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
            let mut thread_id: Option<String> = None;
            let mut subscribed = false;
            let mut pending_prompts = vec!["hello".to_string()];
            let mut req_id = 2u64;
            let mut cur_mode = SessionMode::Input;
            let mut acc = UsageAcc::new();
            let policy = policy_for(false, false);
            let mut pending_approvals = ServerRequests::default();
            let mut input = TurnInput::default();
            let mut pending_switch = None;
            handle_message(
                &reply,
                &store,
                &conv,
                "s",
                &out_tx,
                &mut thread_id,
                &mut subscribed,
                &mut pending_prompts,
                &mut req_id,
                &mut cur_mode,
                &mut acc,
                &policy,
                &mut pending_approvals,
                &mut input,
                &mut pending_switch,
                false,
            );
            assert!(thread_id.is_none());
            assert!(!subscribed);
            assert_eq!(pending_prompts, vec!["hello".to_string()]);
            // Only the skill list is asked for again, now the roots landed.
            let ask = out_rx.try_recv().unwrap();
            assert_eq!(ask["method"], "skills/list");
            assert_eq!(ask["params"]["forceReload"], true);
            assert!(out_rx.try_recv().is_err(), "nothing else is sent in reply");
        }
    }

    #[test]
    fn thread_started_notification_bootstraps_headless_but_never_hybrid() {
        // The `headless &&` gate is load-bearing: in hybrid mode this
        // notification only means the TUI's thread exists — we are NOT
        // subscribed to its stream until thread/resume succeeds. Dropping the
        // gate would mark hybrid subscribed with a silent, empty GUI pane.
        for headless in [true, false] {
            // Throwaway uuid id: the headless arm records a real sidecar under
            // ~/.workspacer/codex-threads (cleaned up via forget_thread).
            let sid = format!("wks-codex-test-{}", uuid::Uuid::new_v4());
            let store = SessionStore::new();
            store.register_managed(&sid, "/w", "codex");
            let conv = ConversationStore::new();
            let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
            let mut thread_id: Option<String> = None;
            let mut subscribed = false;
            let mut pending_prompts = vec!["hi".to_string()];
            let mut req_id = 2u64;
            let mut cur_mode = SessionMode::Input;
            let mut acc = UsageAcc::new();
            let policy = policy_for(headless, false);
            let mut pending_approvals = ServerRequests::default();
            let mut input = TurnInput::default();
            let mut pending_switch = None;

            handle_message(
                &json!({ "jsonrpc": "2.0", "method": "thread/started",
                    "params": { "threadId": "th-n" } }),
                &store,
                &conv,
                &sid,
                &out_tx,
                &mut thread_id,
                &mut subscribed,
                &mut pending_prompts,
                &mut req_id,
                &mut cur_mode,
                &mut acc,
                &policy,
                &mut pending_approvals,
                &mut input,
                &mut pending_switch,
                headless,
            );

            if headless {
                // Wire-drift fallback: the id-101 response didn't carry the
                // thread id, so the notification bootstraps the session.
                assert_eq!(thread_id.as_deref(), Some("th-n"));
                assert!(subscribed);
                assert!(pending_prompts.is_empty(), "early prompt flushed");
                let sent = out_rx.try_recv().expect("flushed turn/start");
                assert_eq!(sent["method"], "turn/start");
                assert_eq!(sent["params"]["threadId"], "th-n");
                assert_eq!(sent["params"]["input"][0]["text"], "hi");
                super::super::codex_rollout::forget_thread(&sid);
            } else {
                // Hybrid must go through the id-100 discover → thread/resume
                // path; the notification alone changes nothing.
                assert_eq!(thread_id, None, "hybrid must not adopt the thread");
                assert!(!subscribed, "hybrid is not subscribed by notification");
                assert_eq!(pending_prompts, vec!["hi".to_string()]);
                assert!(out_rx.try_recv().is_err(), "nothing sent in hybrid");
            }
        }
    }

    #[test]
    fn headless_thread_start_error_surfaces_and_does_not_subscribe() {
        // Headless has no rollout fallback by design, so the id-101 error arm
        // is the pane's only death rattle: the failure must land in the
        // conversation, and the early `return` must keep the generic
        // thread_id-discovery block from misreading the error response.
        use crate::session::conversation::ConversationItem;
        let store = SessionStore::new();
        store.register_managed("s-err", "/w", "codex");
        let conv = ConversationStore::new();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
        let mut thread_id: Option<String> = None;
        let mut subscribed = false;
        let mut pending_prompts = vec!["hi".to_string()];
        let mut req_id = 2u64;
        let mut cur_mode = SessionMode::Input;
        let mut acc = UsageAcc::new();
        let policy = policy_for(true, false);
        let mut pending_approvals = ServerRequests::default();
        let mut input = TurnInput::default();
        let mut pending_switch = None;

        handle_message(
            &json!({ "jsonrpc": "2.0", "id": 101,
                "error": { "code": -1, "message": "boom" } }),
            &store,
            &conv,
            "s-err",
            &out_tx,
            &mut thread_id,
            &mut subscribed,
            &mut pending_prompts,
            &mut req_id,
            &mut cur_mode,
            &mut acc,
            &policy,
            &mut pending_approvals,
            &mut input,
            &mut pending_switch,
            true,
        );

        // The failure is surfaced in the conversation (rides as marked
        // assistant text — see apply_updates' Error arm)…
        let (_seq, items) = conv.snapshot("s-err").expect("error item recorded");
        assert!(
            items.iter().any(|i| matches!(
                i,
                ConversationItem::AssistantText { text, .. } if text.contains("thread/start failed")
            )),
            "conversation carries the thread/start failure: {items:?}"
        );
        // …and nothing pretends the session has a thread.
        assert_eq!(thread_id, None);
        assert!(!subscribed);
        assert_eq!(
            pending_prompts,
            vec!["hi".to_string()],
            "prompts are not flushed into a dead thread"
        );
        assert!(out_rx.try_recv().is_err(), "nothing emitted on the wire");
    }

    #[test]
    fn id_101_after_thread_started_is_not_treated_as_thread_start() {
        // `req_id` (user turns + live model/effort switches) only ever increments,
        // so a long-lived headless session eventually hands a turn the id 101 — the
        // very id used ONCE at bootstrap for `thread/start`. That turn's JSON-RPC
        // response must NOT be misrouted through the id-101 thread/start handler,
        // which would surface a spurious "thread/start failed" into the conversation.
        use crate::session::conversation::ConversationItem;
        let store = SessionStore::new();
        store.register_managed("s-101", "/w", "codex");
        let conv = ConversationStore::new();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
        // Thread already established and subscribed — bootstrap is long done.
        let mut thread_id = Some("t-live".to_string());
        let mut subscribed = true;
        let mut pending_prompts: Vec<String> = Vec::new();
        // The counter has climbed to 101 across ~98 prior turns/switches.
        let mut req_id = 101u64;
        let mut cur_mode = SessionMode::Responding;
        let mut acc = UsageAcc::new();
        let policy = policy_for(true, false);
        let mut pending_approvals = ServerRequests::default();
        let mut input = TurnInput::default();
        let mut pending_switch = None;

        // A turn sent with id 101 fails; Codex replies with an error at id 101.
        handle_message(
            &json!({ "jsonrpc": "2.0", "id": 101,
                "error": { "code": -1, "message": "turn boom" } }),
            &store,
            &conv,
            "s-101",
            &out_tx,
            &mut thread_id,
            &mut subscribed,
            &mut pending_prompts,
            &mut req_id,
            &mut cur_mode,
            &mut acc,
            &policy,
            &mut pending_approvals,
            &mut input,
            &mut pending_switch,
            true,
        );

        // The live thread must be left intact…
        assert_eq!(thread_id.as_deref(), Some("t-live"));
        assert!(subscribed);
        // …and NO spurious "thread/start failed" may land in the conversation.
        if let Some((_seq, items)) = conv.snapshot("s-101") {
            assert!(
                !items.iter().any(|i| matches!(
                    i,
                    ConversationItem::AssistantText { text, .. } if text.contains("thread/start failed")
                )),
                "id-101 turn response must not surface a thread/start failure: {items:?}"
            );
        }
        assert!(out_rx.try_recv().is_err(), "nothing emitted on the wire");
    }

    #[test]
    fn thread_id_of_reads_every_wire_shape() {
        assert_eq!(
            thread_id_of(Some(&json!({ "threadId": "a" }))).as_deref(),
            Some("a")
        );
        assert_eq!(
            thread_id_of(Some(&json!({ "thread_id": "b" }))).as_deref(),
            Some("b")
        );
        assert_eq!(
            thread_id_of(Some(&json!({ "thread": { "id": "c" } }))).as_deref(),
            Some("c")
        );
        assert!(thread_id_of(Some(&json!({ "other": 1 }))).is_none());
    }

    #[test]
    fn concurrent_approvals_surface_fifo_head_and_answer_it() {
        let store = SessionStore::new();
        store.register_managed("s", "/w", "codex");
        let conv = ConversationStore::new();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
        let mut thread_id = Some("t".to_string());
        let mut subscribed = true;
        let mut pending_prompts: Vec<String> = Vec::new();
        let mut req_id = 2u64;
        let mut cur_mode = SessionMode::Responding;
        let mut acc = UsageAcc::new();
        let policy = policy_for(false, false);
        let mut pending_approvals = ServerRequests::default();
        let mut input = TurnInput::default();
        let mut pending_switch = None;

        let approval_req = |id: u64, cmd: &str| {
            json!({
                "jsonrpc": "2.0", "id": id,
                "method": "item/commandExecution/requestApproval",
                "params": { "command": cmd }
            })
        };
        let mut handle =
            |v: &Value, cur_mode: &mut SessionMode, pending_approvals: &mut ServerRequests| {
                handle_message(
                    v,
                    &store,
                    &conv,
                    "s",
                    &out_tx,
                    &mut thread_id,
                    &mut subscribed,
                    &mut pending_prompts,
                    &mut req_id,
                    cur_mode,
                    &mut acc,
                    &policy,
                    pending_approvals,
                    &mut input,
                    &mut pending_switch,
                    false,
                );
            };

        // Two approval requests arrive before the user answers either.
        handle(
            &approval_req(7, "rm -rf /tmp/x"),
            &mut cur_mode,
            &mut pending_approvals,
        );
        handle(
            &approval_req(8, "echo hi"),
            &mut cur_mode,
            &mut pending_approvals,
        );
        assert_eq!(pending_approvals.queue.len(), 2);
        assert_eq!(cur_mode, SessionMode::Approval);
        // The DISPLAYED card is the FIFO head (first request) — a later request
        // must not overwrite it while the head is what a decision answers.
        assert_eq!(
            pending_summary(&store, "s").as_deref(),
            Some("rm -rf /tmp/x")
        );

        // Decision 1 (deny): answers the surfaced (first) request…
        resolve_approval(
            &store,
            "s",
            &out_tx,
            &mut pending_approvals,
            &mut cur_mode,
            &ManagedDecision::from(false),
            true,
        );
        let sent = out_rx.try_recv().expect("first decision forwarded");
        assert_eq!(sent["id"], json!(7));
        assert_eq!(sent["result"]["decision"], "decline");
        // …and the second parked request re-surfaces instead of being dropped.
        assert_eq!(cur_mode, SessionMode::Approval);
        assert_eq!(pending_summary(&store, "s").as_deref(), Some("echo hi"));

        // Decision 2 (approve): answers the second request and resumes the turn.
        resolve_approval(
            &store,
            "s",
            &out_tx,
            &mut pending_approvals,
            &mut cur_mode,
            &ManagedDecision::from(true),
            true,
        );
        let sent = out_rx.try_recv().expect("second decision forwarded");
        assert_eq!(sent["id"], json!(8));
        assert_eq!(sent["result"]["decision"], "accept");
        assert_eq!(cur_mode, SessionMode::Responding);
        assert!(pending_summary(&store, "s").is_none());
        assert!(pending_approvals.queue.is_empty());

        // A stray decision with nothing parked is a no-op, not a panic.
        resolve_approval(
            &store,
            "s",
            &out_tx,
            &mut pending_approvals,
            &mut cur_mode,
            &ManagedDecision::from(true),
            true,
        );
        assert!(out_rx.try_recv().is_err());
    }

    #[test]
    fn yolo_approval_is_answered_inline_and_never_parked() {
        let store = SessionStore::new();
        store.register_managed("s2", "/w", "codex");
        let conv = ConversationStore::new();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
        let mut thread_id = Some("t".to_string());
        let mut subscribed = true;
        let mut pending_prompts: Vec<String> = Vec::new();
        let mut req_id = 2u64;
        let mut cur_mode = SessionMode::Responding;
        let mut acc = UsageAcc::new();
        let policy = policy_for(false, true);
        let mut pending_approvals = ServerRequests::default();
        let mut input = TurnInput::default();
        let mut pending_switch = None;

        handle_message(
            &json!({
                "jsonrpc": "2.0", "id": 9,
                "method": "item/commandExecution/requestApproval",
                "params": { "command": "ls" }
            }),
            &store,
            &conv,
            "s2",
            &out_tx,
            &mut thread_id,
            &mut subscribed,
            &mut pending_prompts,
            &mut req_id,
            &mut cur_mode,
            &mut acc,
            &policy,
            &mut pending_approvals,
            &mut input,
            &mut pending_switch,
            false,
        );
        let sent = out_rx.try_recv().expect("yolo auto-accept");
        assert_eq!(sent["id"], json!(9));
        assert_eq!(sent["result"]["decision"], "accept");
        assert!(pending_approvals.queue.is_empty());
        // The stripped PermissionPending must not have flipped the mode either.
        assert_eq!(cur_mode, SessionMode::Responding);
        assert!(pending_summary(&store, "s2").is_none());
    }

    /// The driver's per-message state, so a test can feed app-server messages
    /// through `handle_message` exactly as `run_session` does and read back
    /// what went out on the wire.
    struct Driver {
        sid: &'static str,
        store: SessionStore,
        conv: ConversationStore,
        out_tx: mpsc::UnboundedSender<Value>,
        out_rx: mpsc::UnboundedReceiver<Value>,
        thread_id: Option<String>,
        subscribed: bool,
        pending_prompts: Vec<String>,
        req_id: u64,
        cur_mode: SessionMode,
        acc: UsageAcc,
        policy: TurnPolicy,
        requests: ServerRequests,
        input: TurnInput,
        pending_switch: Option<crate::session::ModelSwitch>,
        headless: bool,
    }

    impl Driver {
        fn new(yolo: bool) -> Self {
            let sid = "drv";
            let store = SessionStore::new();
            store.register_managed(sid, "/w", "codex");
            let (out_tx, out_rx) = mpsc::unbounded_channel::<Value>();
            Self {
                sid,
                store,
                conv: ConversationStore::new(),
                out_tx,
                out_rx,
                thread_id: Some("th".into()),
                subscribed: true,
                pending_prompts: Vec::new(),
                req_id: 2,
                cur_mode: SessionMode::Responding,
                acc: UsageAcc::new(),
                policy: policy_for(true, yolo),
                requests: ServerRequests::default(),
                input: TurnInput::default(),
                pending_switch: None,
                headless: true,
            }
        }

        fn feed(&mut self, value: Value) {
            handle_message(
                &value,
                &self.store,
                &self.conv,
                self.sid,
                &self.out_tx,
                &mut self.thread_id,
                &mut self.subscribed,
                &mut self.pending_prompts,
                &mut self.req_id,
                &mut self.cur_mode,
                &mut self.acc,
                &self.policy,
                &mut self.requests,
                &mut self.input,
                &mut self.pending_switch,
                self.headless,
            );
        }

        fn send(&mut self, text: &str, delivery: Delivery) {
            let tid = self.thread_id.clone().unwrap();
            self.input.submit(
                &self.out_tx,
                &mut self.req_id,
                &tid,
                text.into(),
                delivery,
                &self.policy,
            );
        }

        fn answer(&mut self, answer: ManagedAnswer) -> Option<String> {
            resolve_question(
                &self.store,
                self.sid,
                &self.out_tx,
                &mut self.requests,
                &mut self.cur_mode,
                &answer,
                self.input.turns.running(),
            )
        }

        fn decide(&mut self, approve: bool) {
            self.decide_with(ManagedDecision::from(approve));
        }

        fn decide_with(&mut self, decision: ManagedDecision) -> Option<String> {
            resolve_approval(
                &self.store,
                self.sid,
                &self.out_tx,
                &mut self.requests,
                &mut self.cur_mode,
                &decision,
                self.input.turns.running(),
            )
        }

        fn sent(&mut self) -> Vec<Value> {
            std::iter::from_fn(|| self.out_rx.try_recv().ok()).collect()
        }

        fn pending(&self) -> Option<Pending> {
            self.store.get(self.sid).unwrap().pending().cloned()
        }

        fn conversation_text(&self) -> String {
            self.conv
                .snapshot(self.sid)
                .map(|(_, items)| serde_json::to_string(&items).unwrap())
                .unwrap_or_default()
        }

        fn started(&mut self, turn: &str) {
            self.feed(json!({"method":"turn/started","params":{"threadId":"th","turn":{"id":turn,"status":"inProgress"}}}));
        }

        fn completed(&mut self, turn: &str, status: &str) {
            self.feed(json!({"method":"turn/completed","params":{"threadId":"th","turn":{"id":turn,"status":status}}}));
        }
    }

    fn user_input_request(id: u64, turn: &str) -> Value {
        json!({
            "jsonrpc": "2.0", "id": id, "method": "item/tool/requestUserInput",
            "params": {
                "threadId": "th", "turnId": turn, "itemId": "call-1", "isBlocking": true,
                "questions": [
                    {
                        "id": "scope", "header": "Scope", "question": "How wide should the change go?",
                        "isOther": true, "isSecret": false,
                        "options": [
                            { "label": "Narrow", "description": "Only the driver" },
                            { "label": "Wide", "description": "" }
                        ]
                    },
                    {
                        "id": "token", "header": "Token", "question": "Paste the deploy token",
                        "isOther": false, "isSecret": true, "options": null
                    }
                ]
            }
        })
    }

    fn answers(list: &[&str], kinds: &[&str]) -> ManagedAnswer {
        ManagedAnswer {
            option: None,
            text: None,
            answers: Some(list.iter().map(|s| s.to_string()).collect()),
            answer_kinds: Some(kinds.iter().map(|s| s.to_string()).collect()),
            request_id: None,
        }
    }

    #[test]
    fn request_user_input_parks_a_question_card_and_answers_in_codex_shape() {
        let mut d = Driver::new(true);
        d.started("u1");
        d.feed(user_input_request(40, "u1"));
        // Parked even under YOLO, and nothing answered yet.
        assert!(d.sent().is_empty());
        assert_eq!(d.cur_mode, SessionMode::Question);
        let Some(Pending::Question { questions, raw }) = d.pending() else {
            panic!("expected a question card, got {:?}", d.pending());
        };
        assert_eq!(raw["itemId"], "call-1");
        assert_eq!(questions.len(), 2);
        assert_eq!(questions[0].question, "How wide should the change go?");
        assert_eq!(questions[0].header.as_deref(), Some("Scope"));
        assert!(!questions[0].multi_select);
        assert_eq!(questions[0].options[0].label, "Narrow");
        assert_eq!(
            questions[0].options[0].description.as_deref(),
            Some("Only the driver")
        );
        assert_eq!(questions[0].options[1].description, None);
        assert!(!questions[0].secret);
        assert!(questions[1].options.is_empty());
        assert!(questions[1].secret);
        // The card serializes like Claude's, plus `secret` only where set.
        let card = serde_json::to_value(&questions).unwrap();
        assert!(card[0].get("secret").is_none());
        assert_eq!(card[1]["secret"], true);

        // An option number picks its label; free text rides as a user note.
        d.answer(answers(&["2", "s3cr3t"], &["option", "text"]));
        let sent = d.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["id"], json!(40));
        assert_eq!(
            sent[0]["result"],
            json!({ "answers": {
                "scope": { "answers": ["Wide"] },
                "token": { "answers": ["user_note: s3cr3t"] }
            }})
        );
        assert_eq!(d.cur_mode, SessionMode::Responding);
        assert!(d.pending().is_none());
    }

    #[test]
    fn user_input_free_text_and_labels_follow_codex_encoding() {
        let questions = user_input_request(1, "u")["params"]["questions"]
            .as_array()
            .unwrap()
            .clone();
        // An exact label is that option, even when sent as text.
        let r = user_input_response(&questions, &answers(&["Narrow", ""], &["text", "text"]));
        assert_eq!(r["answers"]["scope"]["answers"], json!(["Narrow"]));
        // Unanswered: an empty list, not a missing key.
        assert_eq!(r["answers"]["token"]["answers"], json!([]));
        // Free text on an `isOther` question goes behind "None of the above".
        let r = user_input_response(&questions, &answers(&["Somewhere else"], &[]));
        assert_eq!(
            r["answers"]["scope"]["answers"],
            json!(["None of the above", "user_note: Somewhere else"])
        );
        // A "text"-tagged digit is literal, never option 2.
        let r = user_input_response(&questions, &answers(&["2"], &["text"]));
        assert_eq!(
            r["answers"]["scope"]["answers"],
            json!(["None of the above", "user_note: 2"])
        );
        // The single-answer shape addresses the first question.
        let r = user_input_response(
            &questions,
            &ManagedAnswer {
                option: Some(1),
                text: None,
                answers: None,
                answer_kinds: None,
                request_id: None,
            },
        );
        assert_eq!(r["answers"]["scope"]["answers"], json!(["Narrow"]));
    }

    #[test]
    fn a_question_waits_behind_a_parked_approval_and_answers_route_by_kind() {
        let mut d = Driver::new(false);
        d.started("u1");
        d.feed(json!({
            "jsonrpc": "2.0", "id": 7, "method": "item/commandExecution/requestApproval",
            "params": { "threadId": "th", "turnId": "u1", "command": "rm -rf build" }
        }));
        d.feed(user_input_request(8, "u1"));
        // The approval keeps the card; the question queues behind it.
        assert_eq!(d.cur_mode, SessionMode::Approval);
        assert!(matches!(d.pending(), Some(Pending::Approval { .. })));
        // An answer cannot be for the approval on screen: dropped.
        d.answer(answers(&["1"], &[]));
        assert!(d.sent().is_empty());
        d.decide(true);
        let sent = d.sent();
        assert_eq!(sent[0]["id"], json!(7));
        assert_eq!(sent[0]["result"]["decision"], "accept");
        // Now the question is up, and a stray decision cannot answer it.
        assert_eq!(d.cur_mode, SessionMode::Question);
        d.decide(false);
        assert!(d.sent().is_empty());
        d.answer(answers(&["1"], &[]));
        let sent = d.sent();
        assert_eq!(sent[0]["id"], json!(8));
        assert_eq!(
            sent[0]["result"]["answers"]["scope"]["answers"],
            json!(["Narrow"])
        );
        assert_eq!(d.cur_mode, SessionMode::Responding);
    }

    #[test]
    fn server_request_resolved_and_turn_end_clear_parked_requests() {
        let mut d = Driver::new(false);
        d.feed(user_input_request(9, "u1"));
        d.feed(json!({
            "jsonrpc": "2.0", "id": 10, "method": "item/fileChange/requestApproval",
            "params": { "threadId": "th", "turnId": "u1", "path": "a.rs" }
        }));
        assert_eq!(d.cur_mode, SessionMode::Question);
        // The head is cleared by the server: the queued approval surfaces.
        d.feed(json!({"method":"serverRequest/resolved","params":{"threadId":"th","requestId":9}}));
        assert_eq!(d.cur_mode, SessionMode::Approval);
        assert_eq!(d.requests.queue.len(), 1);
        // A late answer for the cleared question goes nowhere.
        d.answer(answers(&["1"], &[]));
        assert!(d.sent().is_empty());
        // An unknown id changes nothing.
        d.feed(
            json!({"method":"serverRequest/resolved","params":{"threadId":"th","requestId":99}}),
        );
        assert_eq!(d.requests.queue.len(), 1);
        // The turn ending voids its requests even without a resolved notice.
        d.completed("u1", "interrupted");
        assert!(d.requests.queue.is_empty());
        assert!(d.pending().is_none());
        assert_eq!(d.cur_mode, SessionMode::Input);
    }

    #[test]
    fn a_request_from_another_thread_survives_a_turn_end() {
        let mut d = Driver::new(false);
        let mut child = user_input_request(9, "c1");
        child["params"]["threadId"] = json!("child");
        d.feed(child);
        d.completed("u1", "completed");
        // The `Idle` released the card; the still-live request is back on it.
        assert_eq!(d.requests.queue.len(), 1);
        assert!(matches!(d.pending(), Some(Pending::Question { .. })));
        assert_eq!(d.cur_mode, SessionMode::Question);
    }

    #[test]
    fn permissions_approval_answers_with_a_granted_profile_not_a_decision() {
        let request = |id: u64| {
            json!({
                "jsonrpc": "2.0", "id": id, "method": "item/permissions/requestApproval",
                "params": {
                    "threadId": "th", "turnId": "u1", "itemId": "i", "startedAtMs": 1,
                    "cwd": "/w", "reason": "needs the network",
                    "permissions": { "network": { "enabled": true }, "fileSystem": null }
                }
            })
        };
        let mut d = Driver::new(false);
        d.feed(request(20));
        let Some(Pending::Approval { tool, summary, .. }) = d.pending() else {
            panic!("expected an approval card");
        };
        assert_eq!(tool.as_deref(), Some("permissions"));
        assert_eq!(summary.as_deref(), Some("needs the network"));
        d.decide(true);
        assert_eq!(
            d.sent()[0]["result"],
            json!({ "permissions": { "network": { "enabled": true } }, "scope": "turn" })
        );
        d.feed(request(21));
        d.decide(false);
        assert_eq!(
            d.sent()[0]["result"],
            json!({ "permissions": {}, "scope": "turn" })
        );
        // YOLO grants inline, in the same shape.
        let mut d = Driver::new(true);
        d.feed(request(22));
        let sent = d.sent();
        assert_eq!(sent[0]["id"], json!(22));
        assert_eq!(sent[0]["result"]["permissions"]["network"]["enabled"], true);
        assert!(d.requests.queue.is_empty());
    }

    #[test]
    fn an_unsupported_mcp_elicitation_is_declined_at_once_with_a_visible_notice() {
        let mut d = Driver::new(false);
        // A nested object is not a flat MCP form: the card cannot carry it.
        d.feed(json!({
            "jsonrpc": "2.0", "id": 30, "method": "mcpServer/elicitation/request",
            "params": {
                "threadId": "th", "turnId": "u1", "serverName": "github",
                "mode": "form", "message": "Which repository?", "_meta": null,
                "requestedSchema": { "type": "object", "properties": {
                    "repo": { "type": "object", "properties": {} } } }
            }
        }));
        let sent = d.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["id"], json!(30));
        assert_eq!(sent[0]["result"]["action"], "decline");
        assert!(d.requests.queue.is_empty());
        let text = d.conversation_text();
        assert!(text.contains("`github` asked for input"), "{text}");
        assert!(text.contains("Which repository?"), "{text}");
        // A driver notice: its own `assistant_text`, flagged so no client
        // glues it onto the agent's reply.
        assert!(text.contains(r#""kind":"assistant_text""#), "{text}");
        assert!(text.contains(r#""notice":true"#), "{text}");
    }

    #[test]
    fn unknown_server_requests_get_method_not_found_immediately() {
        let mut d = Driver::new(false);
        for (id, method) in [
            (31, "item/tool/call"),
            (32, "account/chatgptAuthTokens/refresh"),
            (33, "currentTime/read"),
            (34, "item/tool/call"),
        ] {
            d.feed(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": {} }));
            let sent = d.sent();
            assert_eq!(sent.len(), 1, "{method}");
            assert_eq!(sent[0]["id"], json!(id));
            assert_eq!(sent[0]["error"]["code"], json!(-32601));
            assert_eq!(
                sent[0]["error"]["message"],
                format!("workspacer does not support {method}")
            );
        }
        // Logged once per method, not once per request.
        assert_eq!(d.requests.unsupported_logged.len(), 3);
        // A notification (no id) is never answered.
        d.feed(json!({ "method": "some/notification", "params": {} }));
        assert!(d.sent().is_empty());
    }

    #[test]
    fn a_send_starts_a_turn_when_idle_and_steers_a_running_one() {
        let mut d = Driver::new(false);
        d.send("first", Delivery::Steer);
        let sent = d.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["method"], "turn/start");
        // Sent between our turn/start and the turn's id: held, not a second start.
        d.send("second", Delivery::Steer);
        assert!(d.sent().is_empty());
        d.started("u1");
        let sent = d.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["method"], "turn/steer");
        assert_eq!(sent[0]["params"]["expectedTurnId"], "u1");
        assert_eq!(sent[0]["params"]["threadId"], "th");
        assert_eq!(sent[0]["params"]["input"][0]["text"], "second");
        assert!(sent[0]["params"]["clientUserMessageId"].is_string());
        // While it runs, a send steers too — but only once the steer before
        // it is acknowledged, so the two can never land out of order.
        d.send("third", Delivery::Steer);
        assert!(d.sent().is_empty(), "held behind the unacknowledged steer");
        d.feed(json!({ "id": sent[0]["id"], "result": { "turnId": "u1" } }));
        let third = d.sent();
        assert_eq!(third[0]["method"], "turn/steer");
        assert_ne!(
            third[0]["params"]["clientUserMessageId"],
            sent[0]["params"]["clientUserMessageId"]
        );
        // Once it ends, the next send is a fresh turn again.
        d.feed(json!({ "id": third[0]["id"], "result": { "turnId": "u1" } }));
        d.completed("u1", "completed");
        d.send("fourth", Delivery::Steer);
        assert_eq!(d.sent()[0]["method"], "turn/start");
    }

    #[test]
    fn a_refused_steer_is_redelivered_never_lost() {
        // The turn ended under the steer: it becomes the next turn.
        let mut d = Driver::new(false);
        d.started("u1");
        d.send("late", Delivery::Steer);
        let steer = d.sent().remove(0);
        d.completed("u1", "completed");
        d.feed(json!({ "id": steer["id"], "error": { "code": -32600, "message": "no active turn to steer" } }));
        let sent = d.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["method"], "turn/start");
        assert_eq!(sent[0]["params"]["input"][0]["text"], "late");
        // A refusal is recovered, not shown as an error.
        assert!(!d.conversation_text().contains("Error"));

        // The turn is still running but cannot be steered (a review turn): the
        // message waits for it to end, then starts the next turn.
        let mut d = Driver::new(false);
        d.started("r1");
        d.send("after review", Delivery::Steer);
        let steer = d.sent().remove(0);
        d.feed(json!({ "id": steer["id"], "error": {
            "code": -32600, "message": "cannot steer a review turn",
            "data": { "codexErrorInfo": { "activeTurnNotSteerable": { "turnKind": "review" } } }
        }}));
        assert!(d.sent().is_empty(), "no retry into the unsteerable turn");
        d.completed("r1", "completed");
        let sent = d.sent();
        assert_eq!(sent[0]["method"], "turn/start");
        assert_eq!(sent[0]["params"]["input"][0]["text"], "after review");

        // Another turn replaced the expected one: steer into the new one.
        let mut d = Driver::new(false);
        d.started("a1");
        d.send("moving target", Delivery::Steer);
        let steer = d.sent().remove(0);
        d.completed("a1", "completed");
        d.started("a2");
        d.feed(json!({ "id": steer["id"], "error": { "code": -32600, "message": "expected active turn id `a1` but found `a2`" } }));
        let sent = d.sent();
        assert_eq!(sent[0]["method"], "turn/steer");
        assert_eq!(sent[0]["params"]["expectedTurnId"], "a2");
    }

    #[test]
    fn attached_images_ride_turn_start_and_steer_as_local_image_items() {
        use crate::session::images::{self, tests as fixture, ImageUse};
        let dir = fixture::dir();
        let upload = fixture::put(&dir, "m-1-abcdef01.png", &fixture::png(2, 2));
        let copy =
            || images::prepare_in(std::slice::from_ref(&upload), ImageUse::Copy, &dir).unwrap();
        let mut d = Driver::new(false);
        let tid = d.thread_id.clone().unwrap();
        let first = copy();
        d.input.submit_images(
            &d.out_tx,
            &mut d.req_id,
            &tid,
            "what is this".into(),
            first.clone(),
            Delivery::Steer,
            &d.policy,
        );
        let start = d.sent().remove(0);
        assert_eq!(start["method"], "turn/start");
        assert_eq!(
            start["params"]["input"],
            json!([
                { "type": "localImage", "path": first[0].path },
                { "type": "text", "text": "what is this" }
            ])
        );
        assert_ne!(
            first[0].path.to_string_lossy(),
            upload,
            "codex reads a copy"
        );
        // Mid-turn the same message steers, and a refused steer re-sends the
        // image with it.
        d.started("u1");
        let second = copy();
        d.input.submit_images(
            &d.out_tx,
            &mut d.req_id,
            &tid,
            "and this".into(),
            second.clone(),
            Delivery::Steer,
            &d.policy,
        );
        let steer = d.sent().remove(0);
        assert_eq!(steer["method"], "turn/steer");
        assert_eq!(steer["params"]["input"][0]["type"], "localImage");
        // The turn that read the first copy ends: it goes; the steer still
        // waiting on its answer keeps its copy.
        d.completed("u1", "completed");
        assert!(!first[0].path.exists());
        assert!(second[0].path.exists());
        d.feed(json!({ "id": steer["id"], "error": { "code": -32600, "message": "no active turn to steer" } }));
        let retry = d.sent().remove(0);
        assert_eq!(retry["method"], "turn/start");
        assert_eq!(retry["params"]["input"][0]["path"], json!(second[0].path));
        assert_eq!(retry["params"]["input"][1]["text"], "and this");
        assert!(second[0].path.exists());
        d.started("u2");
        d.completed("u2", "completed");
        assert!(!second[0].path.exists(), "deleted once its turn ended");
        assert!(std::path::Path::new(&upload).exists(), "the upload stays");
        // A session that ends deletes whatever copies it still holds.
        let third = copy();
        d.input.held.push_back(Held {
            text: "later".into(),
            images: third.clone(),
            after_turn: true,
            attempts: 0,
            since: std::time::Instant::now(),
        });
        d.input.discard_images();
        assert!(!third[0].path.exists());
    }

    #[test]
    fn delivery_now_interrupts_the_turn_then_sends_it_as_the_next_one() {
        let mut d = Driver::new(false);
        d.started("u1");
        d.send("stop and do this", Delivery::Now);
        let sent = d.sent();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0]["method"], "turn/interrupt");
        assert_eq!(sent[0]["params"]["turnId"], "u1");
        // An ordinary send behind it keeps its place in line.
        d.send("then this", Delivery::Steer);
        assert!(d.sent().is_empty());
        d.feed(json!({ "id": sent[0]["id"], "result": {} }));
        d.completed("u1", "interrupted");
        let sent = d.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["method"], "turn/start");
        assert_eq!(sent[0]["params"]["input"][0]["text"], "stop and do this");
        d.started("u2");
        let sent = d.sent();
        assert_eq!(sent[0]["method"], "turn/steer");
        assert_eq!(sent[0]["params"]["input"][0]["text"], "then this");
        assert_eq!(sent[0]["params"]["expectedTurnId"], "u2");

        // With nothing running, `now` is just a send.
        let mut d = Driver::new(false);
        d.send("idle now", Delivery::Now);
        assert_eq!(d.sent()[0]["method"], "turn/start");
    }

    #[test]
    fn error_responses_to_our_requests_are_surfaced() {
        let mut d = Driver::new(false);
        d.send("hello", Delivery::Steer);
        let start = d.sent().remove(0);
        d.feed(json!({ "id": start["id"], "error": { "code": -32600, "message": "model `gpt-x` not found" } }));
        let text = d.conversation_text();
        assert!(
            text.contains("codex turn/start failed: model `gpt-x` not found"),
            "{text}"
        );
        // No turn is coming, so the session must not sit in Responding.
        assert_eq!(d.cur_mode, SessionMode::Input);
        // The tracker let go too: the next send is a fresh start.
        d.send("again", Delivery::Steer);
        assert_eq!(d.sent()[0]["method"], "turn/start");

        let mut d = Driver::new(false);
        send_model_switch(
            &d.out_tx,
            &mut d.req_id,
            "th",
            &crate::session::ModelSwitch {
                model: Some("nope".into()),
                effort: None,
            },
            &mut d.input,
        );
        let switch = d.sent().remove(0);
        d.feed(
            json!({ "id": switch["id"], "error": { "code": -32602, "message": "unknown model" } }),
        );
        assert!(d
            .conversation_text()
            .contains("codex thread/settings/update failed: unknown model"));

        // A success is consumed quietly.
        let mut d = Driver::new(false);
        d.send("ok", Delivery::Steer);
        let start = d.sent().remove(0);
        d.feed(json!({ "id": start["id"], "result": { "turn": { "id": "u9", "status": "inProgress" } } }));
        assert!(!d.conversation_text().contains("Error"));
        assert!(d.input.inflight.is_empty());
    }

    #[test]
    fn async_questions_become_a_structured_assistant_item() {
        let item = json!({
            "id": "call-9", "type": "agentMessage", "phase": "finalAnswer", "delivery": "async",
            "text": "Which database?\n- Postgres\n- SQLite\n\nAnything else?",
            "questions": [
                { "title": "Which database?", "options": ["Postgres", "SQLite"] },
                { "title": "Anything else?", "options": null }
            ]
        });
        // Only the completed item carries it (no deltas ever stream).
        assert!(translate("item/started", &json!({ "item": item })).is_empty());
        let updates = translate("item/completed", &json!({ "item": item }));
        assert_eq!(updates.len(), 1);
        let mut d = Driver::new(false);
        d.feed(json!({ "method": "item/completed", "params": { "item": item } }));
        // Non-blocking: nothing parked, no mode change.
        assert!(d.pending().is_none());
        assert_eq!(d.cur_mode, SessionMode::Responding);
        let (_, items) = d.conv.snapshot(d.sid).unwrap();
        let wire = serde_json::to_value(&items).unwrap();
        let mut wire = wire[0].clone();
        assert!(wire["timestamp"].is_string());
        wire.as_object_mut().unwrap().remove("timestamp");
        assert_eq!(
            wire,
            json!({
                "kind": "assistant_text",
                "text": "Which database?\n- Postgres\n- SQLite\n\nAnything else?",
                "questions": [
                    { "title": "Which database?", "options": ["Postgres", "SQLite"] },
                    { "title": "Anything else?", "options": [] }
                ],
                "async": true,
                "item_id": "call-9"
            })
        );
        // Streamed text after it starts a new item rather than folding in.
        d.feed(json!({ "method": "item/agentMessage/delta", "params": { "delta": "Working." } }));
        let (_, items) = d.conv.snapshot(d.sid).unwrap();
        assert_eq!(items.len(), 2);

        // send_message_to_user_async: plain assistant text.
        let message = json!({ "id": "m", "type": "agentMessage", "delivery": "async", "text": "FYI: tests pass" });
        assert!(matches!(
            translate("item/completed", &json!({ "item": message })).as_slice(),
            [AgentUpdate::AssistantText(t)] if t == "FYI: tests pass"
        ));
        // An ordinary streamed message is still not re-emitted on completion.
        let streamed = json!({ "id": "m2", "type": "agentMessage", "text": "streamed" });
        assert!(translate("item/completed", &json!({ "item": streamed })).is_empty());
    }

    fn mcp_tool_approval(id: u64) -> Value {
        json!({
            "jsonrpc": "2.0", "id": id, "method": "mcpServer/elicitation/request",
            "params": {
                // The app-server's real, FLATTENED shape (codex 0.159
                // `McpServerElicitationRequestParams`, `#[serde(flatten)]`).
                "threadId": "th", "turnId": "u1", "serverName": "workspacer_ask",
                "mode": "form",
                "message": "Allow the workspacer_ask MCP server to run tool \"AskUserQuestion\"?",
                "requestedSchema": { "type": "object", "properties": {} },
                "_meta": { "codex_approval_kind": "mcp_tool_call", "persist": ["session", "always"] }
            }
        })
    }

    #[test]
    fn an_mcp_tool_call_approval_elicitation_parks_as_an_approval() {
        let mut d = Driver::new(false);
        d.started("u1");
        d.feed(mcp_tool_approval(50));
        // Never declined behind the user's back: it waits for a decision.
        assert!(d.sent().is_empty());
        assert_eq!(d.cur_mode, SessionMode::Approval);
        let Some(Pending::Approval { tool, summary, .. }) = d.pending() else {
            panic!("expected an approval card, got {:?}", d.pending());
        };
        assert_eq!(tool.as_deref(), Some("mcp workspacer_ask"));
        assert!(summary.unwrap().contains("AskUserQuestion"));
        // No "cannot show" notice: this one is shown.
        assert!(!d.conversation_text().contains("cannot show"));
        d.decide(true);
        let sent = d.sent();
        assert_eq!(sent[0]["id"], json!(50));
        assert_eq!(
            sent[0]["result"],
            json!({ "action": "accept", "content": {}, "_meta": null })
        );
        assert_eq!(d.cur_mode, SessionMode::Responding);

        d.feed(mcp_tool_approval(51));
        d.decide(false);
        assert_eq!(
            d.sent()[0]["result"],
            json!({ "action": "decline", "content": null, "_meta": null })
        );

        // YOLO allows it inline.
        let mut d = Driver::new(true);
        d.feed(mcp_tool_approval(52));
        let sent = d.sent();
        assert_eq!(sent[0]["id"], json!(52));
        assert_eq!(sent[0]["result"]["action"], "accept");
        assert!(d.requests.queue.is_empty());
    }

    /// Approve request `id` with its card's (only) always option.
    fn always(id: u64) -> ManagedDecision {
        ManagedDecision {
            approve: true,
            always_option: Some(format!("{id}:0")),
            request_id: Some(id.to_string()),
            note: None,
        }
    }

    fn command_approval(id: u64, available: Value) -> Value {
        json!({
            "jsonrpc": "2.0", "id": id, "method": "item/commandExecution/requestApproval",
            "params": { "threadId": "th", "turnId": "u1", "itemId": "c1", "startedAtMs": 1,
                        "command": "cargo test", "cwd": "/w", "availableDecisions": available }
        })
    }

    fn always_options_of(d: &Driver) -> Value {
        match d.pending() {
            Some(Pending::Approval { raw, .. }) => raw["always_options"].clone(),
            other => panic!("expected an approval card, got {other:?}"),
        }
    }

    #[test]
    fn an_always_option_is_accept_for_session_when_the_command_offers_it() {
        let mut d = Driver::new(false);
        d.started("u1");
        d.feed(command_approval(
            80,
            json!(["accept", "acceptForSession", "decline", "cancel"]),
        ));
        let Some(Pending::Approval { raw, .. }) = d.pending() else {
            panic!("expected an approval card");
        };
        assert_eq!(raw["pending_id"], "80");
        assert_eq!(
            always_options_of(&d),
            json!([{ "id": "80:0", "label": "Always allow this command for this session",
                     "scope": "session", "kind": "acceptForSession" }])
        );
        assert_eq!(d.decide_with(always(80)), None);
        assert_eq!(
            d.sent()[0]["result"],
            json!({ "decision": "acceptForSession" })
        );

        // codex's own default list often has no session option (just accept,
        // an execpolicy amendment, cancel): nothing is offered, and an option
        // id naming one is refused — never the persistent amendment.
        d.feed(command_approval(81, json!(["accept",
            { "acceptWithExecpolicyAmendment": { "execpolicy_amendment": ["cargo", "test"] } }, "cancel"])));
        assert_eq!(always_options_of(&d), json!([]));
        d.decide_with(always(81));
        assert!(d.sent().is_empty(), "an option the card lacks is dropped");
        d.decide(true);
        assert_eq!(d.sent()[0]["result"], json!({ "decision": "accept" }));
        // A plain yes — which is what the legacy `decision:"always"` becomes —
        // stays a plain accept even when the session option exists.
        d.feed(command_approval(82, json!(["accept", "acceptForSession"])));
        d.decide(true);
        assert_eq!(d.sent()[0]["result"], json!({ "decision": "accept" }));
        // A deny is a deny.
        d.feed(command_approval(83, json!(["accept", "acceptForSession"])));
        d.decide(false);
        assert_eq!(d.sent()[0]["result"], json!({ "decision": "decline" }));
    }

    #[test]
    fn a_stale_always_option_or_card_id_never_reaches_the_next_request() {
        let mut d = Driver::new(false);
        d.started("u1");
        d.feed(command_approval(70, json!(["accept", "acceptForSession"])));
        d.feed(command_approval(71, json!(["accept", "acceptForSession"])));
        // Two clients answer the shown card at once with its always option.
        assert_eq!(d.decide_with(always(70)), None);
        assert_eq!(d.decide_with(always(70)), None);
        let sent = d.sent();
        assert_eq!(
            sent.len(),
            1,
            "the second decision named a card no longer shown"
        );
        assert_eq!(sent[0]["id"], json!(70));
        assert_eq!(sent[0]["result"], json!({ "decision": "acceptForSession" }));
        // 70's option id cannot grant 71, even without a card id.
        d.decide_with(ManagedDecision {
            request_id: None,
            ..always(70)
        });
        assert!(d.sent().is_empty());
        d.decide(true);
        assert_eq!(d.sent()[0]["result"], json!({ "decision": "accept" }));
    }

    #[test]
    fn always_options_scope_file_changes_permissions_and_mcp_tools_to_the_session() {
        let mut d = Driver::new(false);
        d.started("u1");
        d.feed(json!({
            "jsonrpc": "2.0", "id": 84, "method": "item/fileChange/requestApproval",
            "params": { "threadId": "th", "turnId": "u1", "itemId": "f1", "startedAtMs": 1 }
        }));
        assert_eq!(
            always_options_of(&d)[0]["label"],
            "Always allow changes to these files for this session"
        );
        d.decide_with(always(84));
        assert_eq!(
            d.sent()[0]["result"],
            json!({ "decision": "acceptForSession" })
        );
        // A write-access request under a root says so.
        d.feed(json!({
            "jsonrpc": "2.0", "id": 89, "method": "item/fileChange/requestApproval",
            "params": { "threadId": "th", "turnId": "u1", "itemId": "f2", "startedAtMs": 1,
                        "grantRoot": "/w/out" }
        }));
        assert_eq!(
            always_options_of(&d)[0]["label"],
            "Always allow writes under /w/out for this session"
        );
        d.decide(true);
        assert_eq!(d.sent()[0]["result"], json!({ "decision": "accept" }));

        d.feed(json!({
            "jsonrpc": "2.0", "id": 85, "method": "item/permissions/requestApproval",
            "params": { "threadId": "th", "turnId": "u1", "itemId": "p", "startedAtMs": 1,
                        "permissions": { "network": { "enabled": true } } }
        }));
        d.decide_with(always(85));
        assert_eq!(
            d.sent()[0]["result"],
            json!({ "permissions": { "network": { "enabled": true } }, "scope": "session" })
        );

        d.feed(mcp_tool_approval(86));
        assert_eq!(
            always_options_of(&d),
            json!([{ "id": "86:0", "label": "Always allow this tool for this session",
                     "scope": "session", "kind": "mcpPersistSession" }])
        );
        d.decide_with(always(86));
        assert_eq!(
            d.sent()[0]["result"],
            json!({ "action": "accept", "content": {}, "_meta": { "persist": "session" } })
        );
        // A plain yes on the same card never persists.
        d.feed(mcp_tool_approval(90));
        d.decide(true);
        assert_eq!(
            d.sent()[0]["result"],
            json!({ "action": "accept", "content": {}, "_meta": null })
        );
        // No session persistence offered → no option.
        let mut request = mcp_tool_approval(87);
        request["params"]["_meta"]["persist"] = json!("always");
        d.feed(request);
        assert_eq!(always_options_of(&d), json!([]));
        d.decide(true);
        assert_eq!(
            d.sent()[0]["result"],
            json!({ "action": "accept", "content": {}, "_meta": null })
        );
        // A nested `request` object (not what 0.159 sends) still reads.
        let mut nested = mcp_tool_approval(88);
        let params = nested["params"].as_object_mut().unwrap();
        let body: serde_json::Map<String, Value> = ["mode", "message", "requestedSchema", "_meta"]
            .iter()
            .filter_map(|k| params.remove(*k).map(|v| (k.to_string(), v)))
            .collect();
        params.insert("request".into(), Value::Object(body));
        d.feed(nested);
        assert_eq!(d.cur_mode, SessionMode::Approval);
        d.decide_with(always(88));
        assert_eq!(
            d.sent()[0]["result"]["_meta"],
            json!({ "persist": "session" })
        );
    }

    #[test]
    fn a_deny_with_a_note_declines_then_steers_the_note() {
        let mut d = Driver::new(false);
        d.started("u1");
        d.feed(command_approval(90, json!(["accept", "decline"])));
        // A second approval is queued behind the denied one.
        d.feed(command_approval(93, json!(["accept", "decline"])));
        let steer = d.decide_with(ManagedDecision {
            approve: false,
            note: Some("  use the fixture instead ".into()),
            ..ManagedDecision::default()
        });
        let sent = d.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["id"], json!(90));
        assert_eq!(sent[0]["result"], json!({ "decision": "decline" }));
        let text = steer.expect("a note to steer");
        assert!(text.starts_with("Denied "), "{text}");
        assert!(text.ends_with(": use the fixture instead"), "{text}");
        // The queued approval is the card now, untouched by the note.
        assert_eq!(d.cur_mode, SessionMode::Approval);
        assert_eq!(d.requests.queue.len(), 1);
        assert_eq!(d.requests.queue[0].id, json!(93));
        // The run loop sends the note through the ordinary steer path.
        d.send(&text, Delivery::Steer);
        let sent = d.sent();
        assert_eq!(sent[0]["method"], "turn/steer");
        assert_eq!(sent[0]["params"]["input"][0]["text"], text);
        // No note, or an approve, steers nothing.
        assert_eq!(d.decide_with(ManagedDecision::default()), None);
        d.feed(command_approval(92, json!(["accept", "decline"])));
        let approved = d.decide_with(ManagedDecision {
            approve: true,
            note: Some("ignored".into()),
            ..ManagedDecision::default()
        });
        assert_eq!(approved, None);
    }

    fn form_elicitation(id: u64) -> Value {
        json!({
            "jsonrpc": "2.0", "id": id, "method": "mcpServer/elicitation/request",
            "params": {
                "threadId": "th", "turnId": "u1", "serverName": "jira",
                "mode": "form", "message": "New ticket", "_meta": null,
                "requestedSchema": { "type": "object", "properties": {
                    "title": { "type": "string", "title": "Title" },
                    "points": { "type": "integer" },
                    "kind": { "type": "string", "enum": ["bug", "task"], "enumNames": ["Bug", "Task"] },
                    "urgent": { "type": "boolean" }
                }, "required": ["title"] }
            }
        })
    }

    #[test]
    fn a_form_elicitation_parks_as_questions_and_answers_typed_content() {
        // YOLO does not auto-accept it: it needs the user's data.
        let mut d = Driver::new(true);
        d.started("u1");
        d.feed(form_elicitation(93));
        assert!(d.sent().is_empty(), "parked, never auto-answered");
        assert_eq!(d.cur_mode, SessionMode::Question);
        let Some(Pending::Question { questions, raw }) = d.pending() else {
            panic!("expected a question card, got {:?}", d.pending());
        };
        assert_eq!(raw["serverName"], "jira");
        assert_eq!(raw["pending_id"], "93");
        // serde_json's map is sorted: kind, points, title, urgent, then consent.
        let headers: Vec<_> = questions
            .iter()
            .map(|q| q.header.clone().unwrap())
            .collect();
        assert_eq!(headers, ["kind", "points", "Title", "urgent", "jira asks"]);
        assert_eq!(questions[0].options[1].label, "Task");
        assert_eq!(
            d.answer(answers(
                &["2", "5", "Login fails", "Yes", "Submit"],
                &["option", "text", "text", "option", "option"]
            )),
            None
        );
        assert_eq!(
            d.sent()[0]["result"],
            json!({ "action": "accept", "_meta": null,
                    "content": { "kind": "task", "points": 5, "title": "Login fails", "urgent": true } })
        );
        assert_eq!(d.cur_mode, SessionMode::Responding);

        // Declining the consent question declines the form.
        d.feed(form_elicitation(94));
        d.answer(answers(&["", "", "x", "", "Decline"], &[]));
        assert_eq!(
            d.sent()[0]["result"],
            json!({ "action": "decline", "content": null, "_meta": null })
        );
        // An answer the schema rejects is declined, with a notice to show.
        d.feed(form_elicitation(95));
        let notice = d.answer(answers(&["", "lots", "x", "", "1"], &[]));
        assert_eq!(d.sent()[0]["result"]["action"], "decline");
        assert!(notice.expect("a notice").contains("whole number"));
        // An approval decision while the form is the head is dropped, and so
        // is an answer naming another card.
        d.feed(form_elicitation(96));
        d.decide(true);
        let mut stale = answers(&["", "", "x", "", "1"], &[]);
        stale.request_id = Some("95".into());
        assert_eq!(d.answer(stale), None);
        assert!(d.sent().is_empty());
        assert_eq!(d.requests.queue.len(), 1);
        // Free text on the consent question is not a Submit.
        d.answer(answers(&["", "", "x", "", "send it"], &[]));
        assert_eq!(d.sent()[0]["result"]["action"], "decline");
    }

    #[test]
    fn a_url_elicitation_is_open_or_decline() {
        let mut d = Driver::new(false);
        d.started("u1");
        let url = |id: u64| {
            json!({
                "jsonrpc": "2.0", "id": id, "method": "mcpServer/elicitation/request",
                "params": { "threadId": "th", "turnId": "u1", "serverName": "auth",
                            "mode": "url", "message": "Sign in", "_meta": null,
                            "url": "https://example.test/login", "elicitationId": "el-1" }
            })
        };
        d.feed(url(97));
        let Some(Pending::Question { questions, .. }) = d.pending() else {
            panic!("expected a question card");
        };
        assert!(questions[0].question.contains("https://example.test/login"));
        assert_eq!(questions[0].options[0].label, "Open");
        d.answer(ManagedAnswer {
            option: Some(1),
            ..Default::default()
        });
        assert_eq!(
            d.sent()[0]["result"],
            json!({ "action": "accept", "content": null, "_meta": null })
        );
        d.feed(url(98));
        d.answer(ManagedAnswer {
            option: Some(2),
            ..Default::default()
        });
        assert_eq!(d.sent()[0]["result"]["action"], "decline");
        // Only http(s) is ever offered: anything else is declined at once.
        let mut bad = url(99);
        bad["params"]["url"] = json!("javascript:alert(1)");
        d.feed(bad);
        let sent = d.sent();
        assert_eq!(sent[0]["id"], json!(99));
        assert_eq!(sent[0]["result"]["action"], "decline");
        assert!(d.requests.queue.is_empty());
        assert!(d.conversation_text().contains("asked for input"));
    }

    #[test]
    fn a_hybrid_session_never_pre_empts_the_tui() {
        let mut d = Driver::new(false);
        d.headless = false;
        // codex sends a thread's requests to every connection and takes the
        // first reply: what we cannot show is left for the TUI.
        d.feed(json!({ "jsonrpc": "2.0", "id": 60, "method": "item/tool/call", "params": {} }));
        d.feed(json!({
            "jsonrpc": "2.0", "id": 61, "method": "mcpServer/elicitation/request",
            "params": { "threadId": "th", "serverName": "github",
                        "mode": "openai/form", "message": "Which repo?", "_meta": null,
                        "requestedSchema": {} }
        }));
        assert!(d.sent().is_empty(), "nothing answered for the TUI to lose");
        assert!(d
            .conversation_text()
            .contains("answer it in the Terminal view"));
        // What we can show still parks (parking is not a reply)…
        d.feed(user_input_request(62, "u1"));
        assert_eq!(d.cur_mode, SessionMode::Question);
        assert!(d.sent().is_empty());
        // …and an answer given in the TUI clears our card.
        d.feed(
            json!({"method":"serverRequest/resolved","params":{"threadId":"th","requestId":62}}),
        );
        assert!(d.pending().is_none());
    }

    #[test]
    fn a_non_blocking_question_is_answered_empty_when_it_lapses() {
        let mut d = Driver::new(false);
        d.started("u1");
        let mut request = user_input_request(70, "u1");
        request["params"]["isBlocking"] = json!(false);
        d.feed(request);
        d.feed(user_input_request(71, "u1"));
        assert_eq!(d.cur_mode, SessionMode::Question);
        let expire = |d: &mut Driver, after: std::time::Duration| {
            let running = d.input.turns.running();
            expire_parked(
                &d.store,
                d.sid,
                &d.out_tx,
                &mut d.requests,
                &mut d.cur_mode,
                std::time::Instant::now() + after,
                running,
            );
        };
        expire(&mut d, std::time::Duration::from_secs(60));
        assert!(d.sent().is_empty(), "still inside its window");
        expire(
            &mut d,
            NON_BLOCKING_QUESTION_TIMEOUT + std::time::Duration::from_secs(1),
        );
        let sent = d.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["id"], json!(70));
        assert_eq!(sent[0]["result"], json!({ "answers": {} }));
        // The blocking one behind it never lapses; it is on the card now.
        assert_eq!(d.requests.queue.len(), 1);
        assert_eq!(d.requests.queue[0].id, json!(71));
        assert_eq!(d.cur_mode, SessionMode::Question);
        expire(&mut d, std::time::Duration::from_secs(24 * 3600));
        assert!(d.sent().is_empty());
    }

    #[test]
    fn a_refused_steer_keeps_its_place_ahead_of_later_messages() {
        let mut d = Driver::new(false);
        d.started("u1");
        d.send("M1", Delivery::Steer);
        let m1 = d.sent().remove(0);
        assert_eq!(m1["method"], "turn/steer");
        // u1 ends before M1's steer is answered; M2 is sent meanwhile.
        d.completed("u1", "completed");
        d.send("M2", Delivery::Steer);
        assert!(d.sent().is_empty(), "M2 waits behind M1's unanswered steer");
        d.feed(json!({ "id": m1["id"], "error": { "code": -32600, "message": "no active turn to steer" } }));
        let sent = d.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["method"], "turn/start");
        assert_eq!(sent[0]["params"]["input"][0]["text"], "M1");
        d.started("u2");
        let sent = d.sent();
        assert_eq!(sent[0]["method"], "turn/steer");
        assert_eq!(sent[0]["params"]["input"][0]["text"], "M2");
    }

    #[test]
    fn a_stale_turn_never_black_holes_a_message() {
        // A completion for a turn other than the tracked one still means our
        // thread is idle (one turn at a time): the next send starts a turn.
        let mut d = Driver::new(false);
        d.started("u1");
        d.completed("u0", "completed");
        d.send("after", Delivery::Steer);
        assert_eq!(d.sent()[0]["method"], "turn/start");

        // u1's end was missed entirely: the server's "no active turn" makes
        // the message a fresh turn rather than a retry into a ghost.
        let mut d = Driver::new(false);
        d.started("u1");
        d.send("ghost", Delivery::Steer);
        let steer = d.sent().remove(0);
        d.feed(json!({ "id": steer["id"], "error": { "code": -32600, "message": "no active turn to steer" } }));
        let sent = d.sent();
        assert_eq!(sent[0]["method"], "turn/start");
        assert_eq!(sent[0]["params"]["input"][0]["text"], "ghost");
        assert!(d.input.turns.starting);

        // Waiting on a turn that went silent is bounded by the watchdog.
        let mut d = Driver::new(false);
        d.started("r1");
        d.send("after review", Delivery::Steer);
        let steer = d.sent().remove(0);
        d.feed(json!({ "id": steer["id"], "error": {
            "code": -32600, "message": "cannot steer a review turn",
            "data": { "codexErrorInfo": { "activeTurnNotSteerable": { "turnKind": "review" } } }
        }}));
        let tid = d.thread_id.clone().unwrap();
        let now = std::time::Instant::now();
        assert!(!d
            .input
            .watchdog(now, &d.out_tx, &mut d.req_id, &tid, &d.policy));
        assert!(d.sent().is_empty());
        assert!(d.input.watchdog(
            now + STALLED_TURN + std::time::Duration::from_secs(1),
            &d.out_tx,
            &mut d.req_id,
            &tid,
            &d.policy
        ));
        let sent = d.sent();
        assert_eq!(sent[0]["method"], "turn/start");
        assert_eq!(sent[0]["params"]["input"][0]["text"], "after review");
    }

    #[test]
    fn another_threads_turns_are_not_ours_to_steer() {
        let mut d = Driver::new(false);
        d.feed(json!({"method":"turn/started","params":{"threadId":"child","turn":{"id":"c1","status":"inProgress"}}}));
        assert!(d.input.turns.active.is_none());
        d.send("hello", Delivery::Steer);
        assert_eq!(d.sent()[0]["method"], "turn/start");
        d.started("u1");
        // A sub-agent's turn ending does not end ours.
        d.feed(json!({"method":"turn/completed","params":{"threadId":"child","turn":{"id":"c1","status":"completed"}}}));
        assert_eq!(d.input.turns.active.as_deref(), Some("u1"));
    }

    #[test]
    fn releasing_the_card_after_a_turn_ends_reports_input_not_streaming() {
        let mut d = Driver::new(false);
        d.started("u1");
        let mut child = user_input_request(80, "c1");
        child["params"]["threadId"] = json!("child");
        d.feed(child);
        d.completed("u1", "completed");
        assert_eq!(d.cur_mode, SessionMode::Question, "re-parked after Idle");
        d.answer(answers(&["1"], &[]));
        assert_eq!(d.sent()[0]["id"], json!(80));
        // Nothing of ours is running: Input, not Responding.
        assert_eq!(d.cur_mode, SessionMode::Input);
        assert!(d.pending().is_none());
    }

    #[test]
    fn legacy_turn_failed_and_stale_heads_prune_parked_requests() {
        let mut d = Driver::new(false);
        d.started("u1");
        d.feed(user_input_request(90, "u1"));
        d.feed(json!({"method":"turn/failed","params":{"threadId":"th","turnId":"u1","error":{"message":"boom"}}}));
        assert!(d.requests.queue.is_empty());
        assert!(d.pending().is_none());

        // A head left over from an earlier turn of the same thread (its end
        // never seen) cannot block a new turn's request from the card.
        let mut d = Driver::new(false);
        d.feed(user_input_request(91, "old"));
        d.feed(json!({
            "jsonrpc": "2.0", "id": 92, "method": "item/commandExecution/requestApproval",
            "params": { "threadId": "th", "turnId": "new", "command": "ls" }
        }));
        assert_eq!(d.requests.queue.len(), 1);
        assert_eq!(d.cur_mode, SessionMode::Approval);
        assert_eq!(pending_summary(&d.store, d.sid).as_deref(), Some("ls"));
    }
}
