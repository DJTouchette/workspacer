//! Pure translation of `codex app-server` notifications into
//! [`AgentUpdate`]s, including the collab-subagent mapping. No I/O.

use serde_json::{json, Value};

use crate::providers::AgentUpdate;
use crate::session::conversation::AsyncQuestion;
use crate::session::state::{SubagentStatus, SubagentUpdate};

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
            } else if turn_interrupted(params) {
                out.push(AgentUpdate::Interrupted);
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
                    let id = params.get("itemId").and_then(Value::as_str);
                    out.extend(id.map(|id| AgentUpdate::Message(id.to_owned())));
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
            if let Some(u) = crate::providers::rate_limits_from(snap) {
                out.push(u);
            }
        }
        "turn/plan/updated" => {
            if let Some(plan) = crate::providers::plan_from_value(params) {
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
    // Review-mode and proposed-plan items (see `extras`).
    out.extend(super::extras::translate(method, params));
    out
}

/// Map a started/completed `item` to tool updates. `item/started` emits the
/// [`AgentUpdate::ToolUse`] (so a tool isn't recorded twice) and
/// `item/completed` emits the matching [`AgentUpdate::ToolResult`] — the
/// completed `ThreadItem` carries the output fields (`aggregatedOutput` /
/// `exitCode` / mcp `result`), which never appear on the started one.
/// Assistant text and reasoning stream, and what is missing at their end is
/// for [`super::messages::Messages`]; an async message never streams (see
/// [`async_agent_message`]).
pub(crate) fn translate_item(method: &str, item: &Value, out: &mut Vec<AgentUpdate>) {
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
        if let Some(plan) = crate::providers::plan_from_value(item) {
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
    // `ThreadItem::Sleep {id, durationMs}`: Persistent mode's interruptible
    // `sleep` tool (the desktop app's "Resting" — waiting between checks,
    // spending no tokens). Started = resting until now + duration, completed
    // = awake. It also lands as a `sleep` tool card so the transcript shows
    // the wait; new input for the turn ends it early, which `item/completed`
    // reports like a timeout.
    if ty == "sleep" {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let duration_ms = item
            .get("durationMs")
            .or_else(|| item.get("duration_ms"))
            .and_then(Value::as_u64);
        match method {
            "item/started" => {
                out.push(AgentUpdate::Resting(Some(duration_ms.unwrap_or(0))));
                if !id.is_empty() {
                    out.push(AgentUpdate::ToolUse {
                        id,
                        name: "sleep".into(),
                        input: json!({ "durationMs": duration_ms }),
                    });
                }
            }
            "item/completed" => {
                out.push(AgentUpdate::Resting(None));
                if !id.is_empty() {
                    out.push(AgentUpdate::ToolResult {
                        tool_use_id: id,
                        content: "Rested".into(),
                        is_error: false,
                    });
                }
            }
            _ => {}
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

pub(super) fn translate_item_started(
    ty: &str,
    id: String,
    item: &Value,
    out: &mut Vec<AgentUpdate>,
) {
    match ty {
        "commandExecution" => {
            let input = item
                .get("command")
                .and_then(command_as_written)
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
        "imageView" => {
            out.push(AgentUpdate::ToolUse {
                id,
                name: "view_image".into(),
                input: json!({ "path": item["path"] }),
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

/// The text of `ThreadItem::Reasoning {id, summary[], content[]}`: the summary,
/// or the raw `content` when there is none (raw reasoning is opt-in on codex's
/// side).
pub(super) fn reasoning_text(item: &Value) -> String {
    let join = |key: &str| {
        let parts = item[key].as_array().into_iter().flatten();
        let parts = parts.filter_map(Value::as_str);
        let parts: Vec<&str> = parts.filter(|part| !part.trim().is_empty()).collect();
        parts.join("\n\n")
    };
    let summary = join("summary");
    if summary.is_empty() {
        join("content")
    } else {
        summary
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
pub(super) fn async_agent_message(id: String, item: &Value) -> Option<AgentUpdate> {
    let delivery = item.get("delivery").and_then(Value::as_str)?;
    if !delivery.eq_ignore_ascii_case("async") {
        return None;
    }
    let text = item
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let questions = async_questions(item);
    if questions.is_empty() {
        return (!text.is_empty()).then_some(AgentUpdate::AssistantText(text));
    }
    Some(AgentUpdate::AssistantQuestions {
        text,
        questions,
        item_id: (!id.is_empty()).then_some(id),
    })
}

/// The questions a message asks, on the wire and in a rollout.
pub(crate) fn async_questions(item: &Value) -> Vec<AsyncQuestion> {
    let questions = item["questions"].as_array().into_iter().flatten();
    questions
        .filter_map(|question| {
            let title = question["title"].as_str()?.trim();
            let options = question["options"].as_array().into_iter().flatten();
            (!title.is_empty()).then(|| AsyncQuestion {
                title: title.to_string(),
                options: options
                    .filter_map(|option| Some(option.as_str()?.to_owned()))
                    .collect(),
            })
        })
        .collect()
}

/// Map a completed item to the `ToolResult` joined to the started `ToolUse` by
/// item id, normalizing the per-type output fields the same way the rollout
/// path's `function_output_text` does (plain display text + an error flag).
pub(super) fn translate_item_completed(
    ty: &str,
    id: String,
    item: &Value,
    out: &mut Vec<AgentUpdate>,
) {
    // `CommandExecutionStatus` / `PatchApplyStatus` / `McpToolCallStatus`:
    // inProgress | completed | failed (| declined). A decline is surfaced as an
    // error so the card doesn't render as a silent success.
    let failed = matches!(
        item.get("status").and_then(Value::as_str).unwrap_or(""),
        "failed" | "declined"
    );
    match ty {
        "agentMessage" => {
            if let Some(update) = async_agent_message(id.clone(), item) {
                out.extend((!id.is_empty()).then_some(AgentUpdate::Message(id)));
                out.push(update);
            }
        }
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
                            let kind = c.get("kind")?;
                            let kind = kind.get("type").unwrap_or(kind);
                            let mark = match kind.as_str() {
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
        "webSearch" | "imageView" => {
            // Only now is it known what was searched for.
            if ty == "webSearch" {
                out.push(AgentUpdate::ToolUse {
                    id: id.clone(),
                    name: "web_search".into(),
                    input: json!({ "query": item["query"] }),
                });
            }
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

pub(super) fn subagent_from_thread(params: &Value) -> Option<SubagentUpdate> {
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

pub(super) fn subagent_from_activity(item: &Value) -> Option<SubagentUpdate> {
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

pub(super) fn subagents_from_collab_item(item: &Value) -> Vec<SubagentUpdate> {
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

pub(super) fn collab_agent_status(state: &Value) -> SubagentStatus {
    match state.get("status").and_then(Value::as_str).unwrap_or("") {
        "pendingInit" | "running" | "inProgress" => SubagentStatus::Running,
        _ => SubagentStatus::Complete,
    }
}

pub(super) fn collab_tool_status(item: &Value) -> SubagentStatus {
    match item.get("status").and_then(Value::as_str).unwrap_or("") {
        "inProgress" => SubagentStatus::Running,
        _ => SubagentStatus::Complete,
    }
}

pub(super) fn collab_input(item: &Value) -> Value {
    let mut input = json!({
        "tool": item.get("tool").cloned().unwrap_or(Value::Null),
        "receiverThreadIds": item.get("receiverThreadIds").cloned().unwrap_or(Value::Null),
    });
    for key in ["prompt", "model"] {
        if let Some(value) = item[key].as_str().filter(|value| !value.is_empty()) {
            input[key] = json!(value);
        }
    }
    input
}

pub(super) fn collab_result_text(item: &Value) -> (String, bool) {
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

pub(super) fn agent_type_from_path(path: &str) -> Option<String> {
    let last = path.rsplit('/').next().unwrap_or(path);
    let stem = last
        .strip_suffix(".md")
        .or_else(|| last.strip_suffix(".json"))
        .unwrap_or(last)
        .trim();
    (!stem.is_empty()).then(|| stem.to_string())
}

pub(super) fn trimmed_summary(s: &str) -> String {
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
pub(super) fn file_change_input(item: &Value) -> Value {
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
pub(super) fn error_message(err: Option<&Value>) -> Option<String> {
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
pub(super) fn turn_failure(params: &Value) -> Option<String> {
    let turn = params.get("turn")?;
    let msg = error_message(turn.get("error"));
    if msg.is_none() && turn.get("status").and_then(Value::as_str) == Some("failed") {
        // Failed with no message attached — still worth saying so, since the
        // alternative is a session that answers nothing and explains nothing.
        return Some("turn failed".to_string());
    }
    msg
}

/// Whether a `turn/completed` ended because somebody stopped the turn.
pub(super) fn turn_interrupted(params: &Value) -> bool {
    params.pointer("/turn/status").and_then(Value::as_str) == Some("interrupted")
}

/// Flatten a completed `mcpToolCall`'s `result` / `error` into display text +
/// an error flag. The result is an MCP `CallToolResult`: `content` is a list of
/// content items whose text parts carry `text`; `structuredContent` is the
/// typed alternative.
pub(super) fn mcp_result_text(item: &Value) -> (String, bool) {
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

/// The command as the model wrote it, which is all a rollout has of it: without
/// the shell Codex runs it in (`/bin/bash -lc '…'`).
pub(crate) fn command_as_written(command: &Value) -> Option<String> {
    let (whole, parts) = match command {
        Value::String(command) => (command.clone(), shell_words::split(command).ok()),
        Value::Array(parts) => {
            let parts: Option<Vec<&str>> = parts.iter().map(Value::as_str).collect();
            let parts = parts?;
            (
                parts.join(" "),
                Some(parts.into_iter().map(str::to_owned).collect()),
            )
        }
        _ => return None,
    };
    let is_shell = |path: &str| {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        let name = name.strip_suffix(".exe").unwrap_or(name);
        ["bash", "sh", "zsh", "dash", "powershell", "pwsh"].contains(&name)
    };
    let is_how = |how: &str| ["-lc", "-c", "-Command"].contains(&how);
    match parts.as_deref() {
        Some([shell, how, script]) if is_shell(shell) && is_how(how) => Some(script.clone()),
        _ => Some(whole),
    }
}

/// The command string for an approval request, whether it's a plain string or a
/// list of argv parts.
pub(super) fn command_text(params: &Value) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    use crate::providers::{apply_updates, UsageAcc};

    use crate::session::state::SessionMode;

    use crate::session::{ConversationStore, SessionStore};

    // ── Reasoning, compaction and history controls ──────────────────────

    fn reasoning(id: &str, text: &str) -> AgentUpdate {
        AgentUpdate::Reasoning {
            item_id: id.into(),
            text: text.into(),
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
            vec![reasoning("rs_1", "Weighing")]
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
            vec![reasoning("rs_1", "\n\n")]
        );
        assert!(translate(
            "item/reasoning/textDelta",
            &json!({"threadId":"t","turnId":"u","itemId":"rs_1","delta":"raw","contentIndex":0}),
        )
        .is_empty());
    }

    /// The whole of a block: its summary, its raw content only when there is
    /// no summary, nothing for an empty one.
    #[test]
    fn completed_reasoning_prefers_summary_over_content() {
        let text = |summary: &[&str], content: &[&str]| {
            reasoning_text(
                &json!({"type":"reasoning","id":"rs_1","summary":summary,"content":content}),
            )
        };
        assert_eq!(text(&["A", "B"], &["raw"]), "A\n\nB");
        assert_eq!(text(&[], &["raw"]), "raw");
        assert_eq!(text(&[], &[]), "");
        assert!(translate(
            "item/started",
            &json!({"item":{"type":"reasoning","id":"rs_1","summary":[],"content":[]}})
        )
        .is_empty());
    }

    #[test]
    fn sleep_item_rests_and_lands_as_a_sleep_card() {
        assert_eq!(
            translate(
                "item/started",
                &json!({"item":{"type":"sleep","id":"s1","durationMs":120000}})
            ),
            vec![
                AgentUpdate::Resting(Some(120_000)),
                AgentUpdate::ToolUse {
                    id: "s1".into(),
                    name: "sleep".into(),
                    input: json!({ "durationMs": 120000 }),
                },
            ]
        );
        assert_eq!(
            translate(
                "item/completed",
                &json!({"item":{"type":"sleep","id":"s1","durationMs":120000}})
            ),
            vec![
                AgentUpdate::Resting(None),
                AgentUpdate::ToolResult {
                    tool_use_id: "s1".into(),
                    content: "Rested".into(),
                    is_error: false,
                },
            ]
        );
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
        for (status, updates) in [
            ("completed", vec![AgentUpdate::Idle]),
            (
                "interrupted",
                vec![AgentUpdate::Interrupted, AgentUpdate::Idle],
            ),
        ] {
            let p = json!({ "turn": { "id": "t", "items": [], "status": status } });
            assert_eq!(
                translate("turn/completed", &p),
                updates,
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
                input: json!({ "command": "ls" }),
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
    fn a_web_search_is_shown_once_it_says_what_it_searched_for() {
        let p = json!({ "item": { "type": "webSearch", "id": "w1", "query": "" } });
        assert_eq!(translate("item/started", &p), vec![]);
        let p = json!({ "item": { "type": "webSearch", "id": "w1", "query": "rust patterns" } });
        assert_eq!(
            translate("item/completed", &p),
            vec![
                AgentUpdate::ToolUse {
                    id: "w1".into(),
                    name: "web_search".into(),
                    input: json!({ "query": "rust patterns" }),
                },
                AgentUpdate::ToolResult {
                    tool_use_id: "w1".into(),
                    content: String::new(),
                    is_error: false,
                }
            ]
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
    fn legacy_flat_usage_cannot_cross_a_model_epoch_until_a_fresh_pair_arrives() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../../contracts/context-health-cases.json"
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
}
