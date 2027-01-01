//! Pure translation of stream-json events into [`AgentUpdate`]s.

use serde_json::{json, Value};
use workspacer_kernel::sidebar::status::{asks_tool, one_line};

use super::control::approval_summary;
use super::*;
use crate::providers::AgentUpdate;
use crate::session::conversation::{ConversationItem, Decision, TaskFold};
use crate::session::evidence::SessionUse;
use crate::session::state::{
    Capabilities, ContextInventory, ContextItem, CLAUDE_FIVE_HOUR_WINDOW_MINUTES,
    CLAUDE_SEVEN_DAY_WINDOW_MINUTES,
};
use crate::session::store::SessionStore;
use crate::session::transcript::{blocks, flatten_tool_result, Block};

// ── Pure translation ─────────────────────────────────────────────────────────

/// Running token totals across the session. The CLI's `result` events carry
/// *per-turn* token counts (verified: turn 1 `input_tokens: 18`, turn 2 `0`,
/// turn 3 `10`), so the driver accumulates them here to feed the status line's
/// cumulative readout. Cost needs no accumulation — `total_cost_usd` is
/// already session-cumulative on the wire.
#[derive(Debug, Default)]
pub struct StreamTotals {
    pub(super) input: u64,
    pub(super) output: u64,
    /// The MAIN session's current model, as `system/init` and each
    /// `message_start` name it.
    ///
    /// Kept only so the `result` frame can pick the session's OWN entry out of
    /// `modelUsage`, which is keyed by model id and holds one entry per model
    /// that ran during the turn — the main thread's plus every sub-agent's. See
    /// the `result` arm.
    pub(super) model: Option<String>,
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
    pub(super) context_tokens: Option<u64>,
    /// The CLI's incremental task tools (`TaskCreate` / `TaskUpdate` /
    /// `TaskList`) folded into the same session plan `TodoWrite` produces —
    /// the task tools are what Claude Code ships instead of `TodoWrite` now,
    /// and are only present at all because the driver opts in with
    /// `CLAUDE_CODE_ENABLE_TODO_TOOLS` (see [`todo_tools_env`]). Subagent
    /// frames never reach it: `translate` drops them before any arm runs.
    pub(super) tasks: TaskFold,
    /// What this CLI speaks, learned from `system/init` (see [`CliProtocol`]).
    pub(super) protocol: CliProtocol,
    /// An API message began and none of its text has streamed yet: its first
    /// is not a continuation of the reply before ([`super::driver`]).
    pub(super) message_began: bool,
    /// The API message the current stream events belong to (`message_start`),
    /// for thinking deltas that do not name it themselves.
    pub(super) message_id: Option<String>,
    /// The message the assistant text last sent on was of.
    pub(super) text_message: Option<String>,
    /// The latest API message whose thinking streamed as deltas: its whole
    /// thinking block in the `assistant` frame must not be shown again.
    pub(super) thinking_streamed: Option<String>,
    /// Code Mode (`REPL`) calls made by the main thread, and the calls their
    /// scripts made that already became tool cards. See [`script_call`].
    pub(super) scripts: ScriptCalls,
    /// What the session was used for, this life included.
    pub(super) used: UseTally,
    /// The calls Claude refused by itself. See [`Refusals`].
    pub(super) refusals: Refusals,
}

/// Tool calls the CLI refused without asking anybody: Auto mode's safety
/// check, a deny rule, `dontAsk`. Each is one `system/permission_denied` frame
/// (observed live on CLI 2.1.358), sent after the `assistant` frame that makes
/// the call and before its error result:
///
/// ```json
/// {"type":"system","subtype":"permission_denied","tool_name":"Bash",
///  "tool_use_id":"toolu_…","decision_reason_type":"classifier",
///  "decision_reason_code":"auto_mode_no_check_in_session",
///  "decision_reason":"…","message":"…to the model…","agent_id":"…subagent…"}
/// ```
///
/// The turn is stuck on the last refusal until a call the agent made *after
/// seeing it* works. A call beside it in the same API message was made without
/// knowing (its frame can still follow the refusal), so it proves nothing.
#[derive(Debug, Default)]
pub(super) struct Refusals {
    /// The API message whose calls came last.
    message: String,
    /// What that message's calls ask for, by id.
    asked: std::collections::HashMap<String, Option<String>>,
    /// While stuck: the message that made the refused call.
    stuck: Option<String>,
    /// The calls made since, not answered yet.
    since: std::collections::HashSet<String>,
}

impl Refusals {
    /// The main thread calls `name`; `message` is the API message it is part
    /// of, or `None` for a call a script makes.
    fn call(&mut self, id: &str, name: &str, input: &Value, message: Option<&str>) {
        if let Some(message) = message {
            if message != self.message {
                self.message = message.to_owned();
                self.asked.clear();
            }
        }
        self.asked
            .insert(id.to_owned(), approval_summary(&json!({ "input": input })));
        // Keeping its checklist is not getting on with the work.
        let bookkeeping = matches!(
            name,
            "TaskCreate" | "TaskUpdate" | "TaskList" | "TaskGet" | "TodoWrite"
        );
        let later = match (&self.stuck, message) {
            (None, _) => false,
            (Some(stuck), Some(message)) => message.is_empty() || stuck != message,
            (Some(_), None) => true,
        };
        if later && !bookkeeping {
            self.since.insert(id.to_owned());
        }
    }

    /// Follow the calls and answers among `updates`, and say after the one
    /// that gets the turn past its refusal that it did. `message`: as
    /// [`Self::call`]'s.
    fn follow(&mut self, updates: Vec<AgentUpdate>, message: Option<&str>) -> Vec<AgentUpdate> {
        let mut out = Vec::with_capacity(updates.len());
        for update in updates {
            let past = match &update {
                AgentUpdate::ToolUse { id, name, input } => {
                    self.call(id, name, input, message);
                    false
                }
                AgentUpdate::ToolResult {
                    tool_use_id,
                    is_error,
                    ..
                } => self.answered(tool_use_id, *is_error),
                _ => false,
            };
            out.push(update);
            if past {
                out.push(AgentUpdate::Unblocked);
            }
        }
        out
    }

    /// A call was answered. Whether the turn gets past its refusal with it.
    fn answered(&mut self, id: &str, is_error: bool) -> bool {
        let past = self.since.remove(id) && !is_error;
        if past {
            self.stuck = None;
            self.since.clear();
        }
        past
    }

    /// `text` was sent to the agent. The user's own words answer a refusal;
    /// what the hub or another agent tells it does not. Whether the turn is
    /// no longer stuck because of it.
    pub(super) fn told(&mut self, text: &str) -> bool {
        if !crate::providers::from_the_user(text) {
            return false;
        }
        self.since.clear();
        self.stuck.take().is_some()
    }

    /// One `system/permission_denied` frame.
    fn refuse(&mut self, frame: &Value) -> AgentUpdate {
        let text = |key: &str| frame.get(key).and_then(Value::as_str).unwrap_or("").trim();
        let (call, tool) = (text("tool_use_id"), text("tool_name"));
        let own = text("agent_id").is_empty()
            && frame.get("parent_tool_use_id").is_none_or(Value::is_null);
        let auto = text("decision_reason_type") == "classifier";
        // `message` is written to the model; the rest is for people.
        let why = match (text("decision_reason_code"), text("decision_reason")) {
            ("auto_mode_no_check_in_session", _) => {
                "its safety check does not run in this session. Another permission mode would let it ask you"
            }
            (_, "") if auto => "its safety check refused it",
            (_, "") => text("message"),
            (_, reason) => reason,
        };
        let who = if auto { "Auto mode" } else { "Claude" };
        let summary = self.asked.get(call).cloned().flatten().filter(|_| own);
        let holds = own.then(|| {
            self.stuck = Some(self.message.clone());
            self.since.clear();
            // An alert has room for one line, and the reason must fit too.
            let about = summary.as_deref().unwrap_or("").trim();
            let about = about.lines().next().unwrap_or("");
            let mut what = asks_tool(tool, about);
            if what.chars().count() > WHAT_CHARS {
                what = what.chars().take(WHAT_CHARS).collect::<String>() + "…";
            }
            let what = what.trim_end_matches('.');
            match one_line(why).as_str() {
                "" => format!("{who} blocked {what}"),
                why => format!("{who} blocked {what} ({})", why.trim_end_matches('.')),
            }
        });
        let note = match (auto, why) {
            (true, why) => format!("Auto mode: {why}"),
            (false, why) => why.to_owned(),
        };
        let note = if own {
            note
        } else {
            format!("A subagent’s call. {note}")
        };
        AgentUpdate::Blocked {
            decision: Decision::blocked(call, tool, summary.as_deref(), &note, own),
            holds,
        }
    }
}

/// How much of a refused call its turn's reason names.
const WHAT_CHARS: usize = 70;

/// Whether a `result` is an error only by name: the turn ran to its end, but
/// Auto mode could not check some of its calls and refused them. `result` then
/// holds the agent's closing words, not an error's, and `is_error` is set.
fn only_unchecked(result: &Value) -> bool {
    result.get("subtype").and_then(Value::as_str) == Some("success")
        && result.get("terminal_reason").and_then(Value::as_str) == Some("completed")
        && result
            .get("permission_denials")
            .and_then(Value::as_array)
            .is_some_and(|denials| {
                denials.iter().any(|denial| {
                    denial
                        .get("auto_mode_unchecked")
                        .is_some_and(Value::is_string)
                })
            })
}

/// Whether a `result` says an error ended the turn.
fn failed(result: &Value) -> bool {
    result.get("is_error").and_then(Value::as_bool) == Some(true) && !only_unchecked(result)
}

/// The running count of a stream session's use: what no hook reports on this
/// transport. Fed by the driver as frames pass, live or replayed from a
/// shim's journal alike, and published through [`SessionStore::raise_use`],
/// which only ever goes up: a replay that starts from the count its life
/// began with arrives at the same number, plus whatever the CLI did while no
/// engine was watching.
///
/// Counted as prompts: every message a client sent, a person's or another
/// agent's (both start or steer a turn, as they do for a terminal agent's
/// `UserPromptSubmit`). Not counted: `/compact`, which Workspacer also sends
/// by itself and says nothing to the agent, and turns the CLI starts on its
/// own (a background task's completion), which no message of ours began.
#[derive(Debug, Default)]
pub(super) struct UseTally {
    total: SessionUse,
    /// The tool calls counted, so a block seen in two frames counts once.
    calls: std::collections::HashSet<String>,
    /// Whether the next message can be the session's first.
    names_first: bool,
}

impl From<SessionUse> for UseTally {
    fn from(total: SessionUse) -> Self {
        Self {
            total,
            ..Self::default()
        }
    }
}

impl UseTally {
    /// `fresh`: the CLI began a new conversation. One it resumed or forked
    /// has a first message already, which is not the next one sent.
    pub(super) fn first_of(mut self, fresh: bool) -> Self {
        self.names_first = fresh && self.total.prompts == 0;
        self
    }

    pub(super) fn prompt(&mut self, text: &str) {
        let text = text.trim();
        if text == "/compact" || text.starts_with("/compact ") {
            return;
        }
        self.total.prompts += 1;
        if std::mem::take(&mut self.names_first) && !text.is_empty() {
            self.total.first_prompt = Some(text.to_string());
        }
    }

    /// Count one main-thread tool call; `false` when it was counted before.
    pub(super) fn tool_call(&mut self, id: &str) -> bool {
        let new = !id.is_empty() && self.calls.insert(id.to_string());
        self.total.tool_calls += u64::from(new);
        new
    }

    /// Count the calls an `assistant` frame of the main thread makes.
    pub(super) fn tool_calls(&mut self, frame: &Value) -> bool {
        if frame["type"] != "assistant" || !frame["parent_tool_use_id"].is_null() {
            return false;
        }
        let blocks = frame["message"]["content"].as_array();
        let mut new = false;
        for block in blocks.into_iter().flatten() {
            if block["type"] == "tool_use" {
                new |= self.tool_call(block["id"].as_str().unwrap_or(""));
            }
        }
        new
    }

    /// Whether the session was sent messages and drew no tool call yet.
    pub(super) fn only_prompted(&self) -> bool {
        self.total.prompts > 0 && self.total.tool_calls == 0
    }

    /// Count on from the row where it knows more than the journal did (one
    /// that lost a write, or an older engine's, which says no start).
    pub(super) fn catch_up(&mut self, row: SessionUse) {
        self.total.prompts = self.total.prompts.max(row.prompts);
        self.total.tool_calls = self.total.tool_calls.max(row.tool_calls);
    }

    pub(super) fn publish(&self, store: &SessionStore, session_id: &str) {
        store.raise_use(session_id, &self.total);
    }
}

/// Code Mode bookkeeping for [`translate`].
///
/// In Code Mode (`CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1`) the model calls one
/// tool, `REPL` (alias `Eval`), whose `{code}` input is JavaScript that makes
/// the real tool calls. The CLI reports each of those calls as a
/// `tool_progress` frame whose `parent_tool_use_id` is the script's tool use
/// and whose `inner_call` (older builds: `repl_call`) names the call and its
/// phase (verified against CLI 2.1.337's `scriptCallFrame`):
///
/// ```json
/// {"type":"tool_progress","tool_use_id":"repl_…","parent_tool_use_id":"toolu_…",
///  "inner_call":{"tool_name":"Edit","tool_input":{…},"tool_use_id":"repl_…",
///                "phase":"start"|"executing"|"complete"|"error"}}
/// ```
///
/// Those become ordinary [`AgentUpdate::ToolUse`] / [`AgentUpdate::ToolResult`]
/// pairs under the inner call's own id (`repl_…` / `toolu_cc_…`), so every
/// consumer that already understands `Edit`, `Bash`, … (the changes list,
/// activity text, summaries) sees what the script did. Only calls of the main
/// thread's own scripts count: a sub-agent's script is the sub-agent's run.
#[derive(Debug, Default)]
pub struct ScriptCalls {
    parents: std::collections::HashSet<String>,
    started: std::collections::HashSet<String>,
    finished: std::collections::HashSet<String>,
}

/// Whether `name` is Claude Code's Code Mode script tool.
pub fn is_script_tool(name: &str) -> bool {
    matches!(name, "REPL" | "Eval")
}

/// Whether `id` names a call a Code Mode script made (the CLI's own test:
/// `repl_` or `toolu_cc_` prefix).
pub fn is_script_call_id(id: &str) -> bool {
    id.starts_with("repl_") || id.starts_with("toolu_cc_")
}

/// One script call's `tool_progress` frame as tool updates (see [`ScriptCalls`]).
fn script_call(value: &Value, scripts: &mut ScriptCalls) -> Vec<AgentUpdate> {
    let mut out = Vec::new();
    let parent = value
        .get("parent_tool_use_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !scripts.parents.contains(parent) {
        return out;
    }
    let (call, name_key, input_key, id_key) = match value.get("inner_call") {
        Some(call) if call.is_object() => (call, "tool_name", "tool_input", "tool_use_id"),
        _ => match value.get("repl_call") {
            Some(call) if call.is_object() => (
                call,
                "inner_tool_name",
                "inner_tool_input",
                "inner_tool_use_id",
            ),
            _ => return out,
        },
    };
    let text = |key: &str| call.get(key).and_then(Value::as_str).unwrap_or("");
    let id = match text(id_key) {
        "" => value
            .get("tool_use_id")
            .and_then(Value::as_str)
            .unwrap_or(""),
        id => id,
    };
    let name = text(name_key);
    if id.is_empty() || name.is_empty() || scripts.finished.contains(id) {
        return out;
    }
    if scripts.started.insert(id.to_string()) {
        let input = call
            .get(input_key)
            .filter(|v| v.is_object())
            .cloned()
            .unwrap_or_else(|| Value::Object(Default::default()));
        // Like a top-level `TodoWrite`: the session plan, not a card.
        if name == "TodoWrite" {
            scripts.finished.insert(id.to_string());
            out.extend(crate::providers::plan_from_value(&input).map(AgentUpdate::Plan));
            return out;
        }
        out.push(AgentUpdate::ToolUse {
            id: id.to_string(),
            name: name.to_string(),
            input,
        });
    }
    let phase = text("phase");
    if matches!(phase, "complete" | "error") {
        scripts.finished.insert(id.to_string());
        out.push(AgentUpdate::ToolResult {
            tool_use_id: id.to_string(),
            content: String::new(),
            is_error: phase == "error",
        });
    }
    out
}

/// Translate one stdout event into typed updates. Pure and total: unknown
/// types / missing fields yield an empty/partial result. `totals` accumulates
/// the per-turn token counts `result` events carry (see [`StreamTotals`]).
pub fn translate(value: &Value, totals: &mut StreamTotals) -> Vec<AgentUpdate> {
    let mut out = Vec::new();
    // A Code Mode script's own tool calls carry the script's tool use as their
    // parent, like sub-agent traffic does, but they are the main thread's work.
    if value.get("type").and_then(Value::as_str) == Some("tool_progress") {
        let calls = script_call(value, &mut totals.scripts);
        return totals.refusals.follow(calls, None);
    }
    // Before the subagent filter: one of a subagent's is told of too.
    if value.get("type").and_then(Value::as_str) == Some("system")
        && value.get("subtype").and_then(Value::as_str) == Some("permission_denied")
    {
        return vec![totals.refusals.refuse(value)];
    }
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
                    totals.message_began = true;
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
                                let message = value
                                    .get("api_message_id")
                                    .and_then(Value::as_str)
                                    .or(totals.message_id.as_deref())
                                    .map(str::to_owned);
                                if message != totals.text_message {
                                    out.extend(message.clone().map(AgentUpdate::Message));
                                    totals.text_message = message;
                                }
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
            let calls_from = out.len();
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
                        if let Some(plan) = crate::providers::plan_from_value(input) {
                            out.push(AgentUpdate::Plan(plan));
                        }
                        continue;
                    }
                    if let Some(id) = id {
                        if is_script_tool(name) {
                            totals.scripts.parents.insert(id.to_string());
                        }
                        // A call a script made already became a card from
                        // its `tool_progress` frames.
                        if is_script_call_id(id) && !totals.scripts.started.insert(id.to_string()) {
                            continue;
                        }
                    }
                    out.push(AgentUpdate::ToolUse {
                        id: id.map(str::to_owned).unwrap_or_default(),
                        name: name.to_string(),
                        input: input.clone(),
                    });
                }
            }
            let calls = out.split_off(calls_from);
            out.extend(totals.refusals.follow(calls, Some(message_id)));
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
                    if is_script_call_id(tid) && !totals.scripts.finished.insert(tid.to_string()) {
                        continue;
                    }
                    out.push(AgentUpdate::ToolResult {
                        tool_use_id: tid.to_string(),
                        content: flatten_tool_result(content),
                        is_error,
                    });
                }
            }
            out = totals.refusals.follow(out, None);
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
            let aborted = was_aborted(value);
            if failed(value) && !aborted {
                let msg = value
                    .get("errors")
                    .and_then(Value::as_array)
                    .and_then(|e| e.first())
                    .and_then(Value::as_str)
                    .or_else(|| value.get("result").and_then(Value::as_str))
                    .or_else(|| value.get("subtype").and_then(Value::as_str))
                    .unwrap_or("turn failed");
                out.push(AgentUpdate::Error(msg.to_string()));
            } else if !aborted {
                let reason = value.get("stop_reason").and_then(Value::as_str);
                out.extend(reason.and_then(|r| crate::providers::cut_short("Claude", r)));
            }
            if aborted {
                out.push(AgentUpdate::Interrupted);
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
            // Newer CLIs (they also send `unifiedWindows`) report utilization
            // as a 0–1 fraction beside a fractional `surpassedThreshold`;
            // older ones sent a 0–100 percent. Read both as a percent, or a
            // 99%-spent window reads as 1% here and in usage reports.
            let fraction = info.get("unifiedWindows").is_some_and(Value::is_object)
                || info
                    .get("surpassedThreshold")
                    .and_then(Value::as_f64)
                    .is_some_and(|t| t <= 1.0);
            let percent = |v: &Value| {
                v.get("utilization").and_then(Value::as_f64).map(|u| {
                    if fraction {
                        u * 100.0
                    } else {
                        u
                    }
                })
            };
            // Refused for this window, and not running on extra usage instead:
            // it is spent, though the event need not say how far.
            let refused = info.get("status").and_then(Value::as_str) == Some("rejected")
                && info.get("isUsingOverage") != Some(&Value::Bool(true));
            let pct = percent(info).or(refused.then_some(100.0));
            let resets = info.get("resetsAt").and_then(Value::as_i64);
            let kind = info.get("rateLimitType").and_then(Value::as_str);
            // `unifiedWindows` reads every window at once; prefer it per window.
            let unified = |name: &str| {
                info.get("unifiedWindows")
                    .and_then(|w| w.get(name))
                    .filter(|w| w.is_object())
                    .map(|w| (percent(w), w.get("resetsAt").and_then(Value::as_i64)))
            };
            if pct.is_some() || resets.is_some() {
                let is_seven_day = kind.is_some_and(|t| t.starts_with("seven_day"));
                let is_overage = kind == Some("overage");
                let bucket = |on: bool| if on { (pct, resets) } else { (None, None) };
                let (five_hour_pct, five_hour_resets_at) =
                    unified("five_hour").unwrap_or_else(|| bucket(!is_seven_day && !is_overage));
                let (seven_day_pct, seven_day_resets_at) =
                    unified("seven_day").unwrap_or_else(|| bucket(is_seven_day));
                let (monthly_pct, monthly_resets_at) = bucket(is_overage);
                // The event names the window but never its length, so stamp the
                // length the name defines, and only for the buckets this event
                // fills. The other buckets carry no reading here.
                let mins = |on: bool, m: u64| on.then_some(m);
                let five_hour_filled = five_hour_pct.is_some() || five_hour_resets_at.is_some();
                let seven_day_filled = seven_day_pct.is_some() || seven_day_resets_at.is_some();
                out.push(AgentUpdate::RateLimits {
                    five_hour_pct,
                    five_hour_resets_at,
                    five_hour_window_minutes: mins(
                        five_hour_filled,
                        CLAUDE_FIVE_HOUR_WINDOW_MINUTES,
                    ),
                    seven_day_pct,
                    seven_day_resets_at,
                    seven_day_window_minutes: mins(
                        seven_day_filled,
                        CLAUDE_SEVEN_DAY_WINDOW_MINUTES,
                    ),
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
pub(super) const AGENT_TASK_TYPES: [&str; 3] =
    ["local_agent", "in_process_teammate", "remote_agent"];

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
pub(super) fn deny_message(reason: Option<String>) -> String {
    match reason {
        Some(reason) => format!("The user denied this tool use and said: {reason}"),
        None => "The user denied this tool use.".into(),
    }
}

pub(super) fn background_tasks_changed(value: &Value) -> Option<(bool, u32)> {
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

/// Whether a `result` is the user's interrupt: `aborted_streaming`, or
/// `aborted_tools` when a tool was running.
fn was_aborted(result: &Value) -> bool {
    matches!(
        result.get("terminal_reason").and_then(Value::as_str),
        Some("aborted_streaming" | "aborted_tools")
    )
}

/// Whether a `result` frame is an interrupt or a fatal error — those always
/// idle (and abandon any running background task), never held busy. A plain
/// user-Esc reports `aborted_streaming`; genuine failures set `is_error`.
pub(super) fn result_is_abort_or_error(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some("result")
        && (was_aborted(value) || failed(value))
}

/// Extract the session's capabilities from the stream `system/init` frame.
/// Counts are array lengths; missing keys read as 0 / `None`.
pub(super) fn capabilities_from_init(v: &Value) -> Capabilities {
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
/// access (that's [`enrich_inventory`](crate::session::inventory::enrich_inventory)'s job). Tolerant of both wire shapes the
/// CLI has used: string lists vs `{name, …}` object lists vs name-keyed maps.
pub(super) fn inventory_from_init(v: &Value) -> ContextInventory {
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

/// Human warning string for a window that crossed its threshold, mirroring the
/// CLI's own "You're close to your …" phrasing.
pub(super) fn rate_limit_warning(kind: Option<&str>, pct: Option<f64>) -> String {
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
pub(super) fn context_window_from_model_usage(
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

pub(super) fn usage_model(model: &str) -> AgentUpdate {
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
pub(super) fn context_tokens_from(usage: Option<&Value>) -> Option<u64> {
    let u = usage?;
    let get = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
    let total =
        get("input_tokens") + get("cache_read_input_tokens") + get("cache_creation_input_tokens");
    (total > 0).then_some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    use crate::providers::{apply_updates, UsageAcc};

    use crate::session::state::SessionMode;

    use crate::session::{ConversationStore, SessionStore};

    #[test]
    fn deny_message_carries_the_users_note() {
        assert_eq!(
            crate::providers::claude_stream::deny_message(None),
            "The user denied this tool use."
        );
        assert_eq!(
            crate::providers::claude_stream::deny_message(Some("run the linter first".into())),
            "The user denied this tool use and said: run the linter first"
        );
    }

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

    /// A Code Mode script call's `tool_progress` frame, as CLI 2.1.337's
    /// `scriptCallFrame` writes it.
    fn script_progress(parent: &str, id: &str, name: &str, input: Value, phase: &str) -> Value {
        json!({ "type": "tool_progress", "tool_use_id": id, "tool_name": name,
            "parent_tool_use_id": parent, "elapsed_time_seconds": 0,
            "inner_call": { "tool_name": name, "tool_input": input, "tool_use_id": id, "phase": phase },
            "repl_call": { "inner_tool_name": name, "inner_tool_input": input,
                "inner_tool_use_id": id, "phase": phase } })
    }

    fn repl_use(id: &str) -> Value {
        json!({ "type": "assistant", "message": { "content": [
            { "type": "tool_use", "id": id, "name": "REPL",
              "input": { "code": "await edit('a.rs', 'x', 'y')", "description": "Bump x" } }
        ]}})
    }

    #[test]
    fn code_mode_script_calls_become_tool_cards_of_their_own() {
        let mut totals = StreamTotals::default();
        let updates = translate(&repl_use("toolu_script"), &mut totals);
        assert!(matches!(&updates[..], [AgentUpdate::ToolUse { name, .. }] if name == "REPL"));
        let edit = json!({ "file_path": "/w/a.rs", "old_string": "x", "new_string": "y" });
        // start → the call's card; executing → nothing new; complete → its result.
        assert_eq!(
            translate(
                &script_progress("toolu_script", "repl_1", "Edit", edit.clone(), "start"),
                &mut totals
            ),
            vec![AgentUpdate::ToolUse {
                id: "repl_1".into(),
                name: "Edit".into(),
                input: edit.clone(),
            }]
        );
        assert!(translate(
            &script_progress("toolu_script", "repl_1", "Edit", edit.clone(), "executing"),
            &mut totals
        )
        .is_empty());
        assert_eq!(
            translate(
                &script_progress("toolu_script", "repl_1", "Edit", edit.clone(), "complete"),
                &mut totals
            ),
            vec![AgentUpdate::ToolResult {
                tool_use_id: "repl_1".into(),
                content: String::new(),
                is_error: false,
            }]
        );
        // A script's TodoWrite is the session plan, as at top level.
        let todos = json!({ "todos": [ { "content": "ship", "status": "in_progress" } ] });
        let updates = translate(
            &script_progress(
                "toolu_script",
                "repl_todo",
                "TodoWrite",
                todos.clone(),
                "start",
            ),
            &mut totals,
        );
        assert!(matches!(&updates[..], [AgentUpdate::Plan(plan)] if plan.steps.len() == 1));
        assert!(translate(
            &script_progress("toolu_script", "repl_todo", "TodoWrite", todos, "complete"),
            &mut totals
        )
        .is_empty());
        // A late duplicate frame for a finished call adds nothing.
        assert!(translate(
            &script_progress("toolu_script", "repl_1", "Edit", edit, "complete"),
            &mut totals
        )
        .is_empty());
        // A call first seen at its error still gets its card, then the error.
        let bash = json!({ "command": "false" });
        let updates = translate(
            &script_progress("toolu_script", "toolu_cc_2", "Bash", bash, "error"),
            &mut totals,
        );
        assert!(matches!(&updates[..], [
            AgentUpdate::ToolUse { id, name, .. },
            AgentUpdate::ToolResult { tool_use_id, is_error: true, .. },
        ] if id == "toolu_cc_2" && name == "Bash" && tool_use_id == "toolu_cc_2"));
    }

    #[test]
    fn code_mode_script_calls_of_sub_agents_and_strangers_are_dropped() {
        let mut totals = StreamTotals::default();
        // No main-thread REPL use names this parent: a sub-agent's script.
        assert!(translate(
            &script_progress("toolu_other", "repl_9", "Bash", json!({}), "start"),
            &mut totals
        )
        .is_empty());
        // A sub-agent's own REPL use never registers as a parent.
        let mut sub = repl_use("toolu_sub_script");
        sub["parent_tool_use_id"] = json!("toolu_agent");
        assert!(translate(&sub, &mut totals).is_empty());
        assert!(translate(
            &script_progress("toolu_sub_script", "repl_8", "Bash", json!({}), "start"),
            &mut totals
        )
        .is_empty());
        // A frame with neither inner_call nor repl_call is not a script call.
        translate(&repl_use("toolu_script"), &mut totals);
        assert!(translate(
            &json!({ "type": "tool_progress", "parent_tool_use_id": "toolu_script",
                     "tool_use_id": "toolu_script", "tool_name": "REPL" }),
            &mut totals
        )
        .is_empty());
    }

    #[test]
    fn code_mode_older_repl_call_shape_and_top_level_echoes_are_deduplicated() {
        let mut totals = StreamTotals::default();
        translate(&repl_use("toolu_script"), &mut totals);
        // Only the older `repl_call` object.
        let frame = json!({ "type": "tool_progress", "parent_tool_use_id": "toolu_script",
            "tool_use_id": "repl_3", "repl_call": { "inner_tool_name": "Read",
            "inner_tool_input": { "file_path": "/w/b.rs" }, "inner_tool_use_id": "repl_3",
            "phase": "start" } });
        assert!(matches!(&translate(&frame, &mut totals)[..],
            [AgentUpdate::ToolUse { id, name, .. }] if id == "repl_3" && name == "Read"));
        // The same call surfacing as a top-level block is not a second card…
        let echo = json!({ "type": "assistant", "message": { "content": [
            { "type": "tool_use", "id": "repl_3", "name": "Read", "input": {} } ]}});
        assert!(translate(&echo, &mut totals).is_empty());
        // …and its result lands once.
        let result = json!({ "type": "user", "message": { "content": [
            { "type": "tool_result", "tool_use_id": "repl_3", "content": "body" } ]}});
        assert_eq!(translate(&result, &mut totals).len(), 1);
        assert!(translate(&result, &mut totals).is_empty());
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
    fn a_result_that_was_refused_or_cut_says_so() {
        let ends = |stop: &str| {
            let result = json!({ "type": "result", "subtype": "success", "is_error": false, "stop_reason": stop });
            let mut updates = translate(&result, &mut StreamTotals::default());
            updates.retain(|update| matches!(update, AgentUpdate::CutShort(_)));
            updates.len()
        };
        assert_eq!(["end_turn", "refusal", "max_tokens"].map(ends), [0, 1, 1]);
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
    fn a_refused_window_is_spent_though_the_event_gives_no_share() {
        let five_hour = |info: Value| {
            t(json!({ "type": "rate_limit_event", "rate_limit_info": info }))
                .into_iter()
                .find_map(|update| match update {
                    AgentUpdate::RateLimits { five_hour_pct, .. } => Some(five_hour_pct),
                    _ => None,
                })
        };
        let info = json!({ "status": "rejected", "rateLimitType": "five_hour", "resetsAt": 9 });
        assert_eq!(five_hour(info.clone()), Some(Some(100.0)));
        for (key, value) in [
            ("isUsingOverage", json!(true)),
            ("status", json!("allowed")),
        ] {
            let mut info = info.clone();
            info[key] = value;
            assert_eq!(five_hour(info), Some(None), "{key}");
        }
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

    /// The shape CLI 2.1.333 sends: utilization as a 0–1 fraction beside a
    /// fractional threshold, with every window in `unifiedWindows`. A 99%-spent
    /// 5h window must read 99, not 1, and the weekly window rides along.
    #[test]
    fn fractional_utilization_and_unified_windows_read_as_percents() {
        let updates = t(json!({ "type": "rate_limit_event", "rate_limit_info": {
            "status": "allowed_warning", "resetsAt": 1796151000, "rateLimitType": "five_hour",
            "utilization": 0.99, "overageStatus": "rejected",
            "overageDisabledReason": "out_of_credits", "isUsingOverage": false,
            "surpassedThreshold": 0.9,
            "unifiedWindows": {
                "five_hour": { "utilization": 0.99, "resetsAt": 1796151000,
                    "status": "allowed_warning", "surpassedThreshold": 0.9 },
                "seven_day": { "utilization": 0.33, "resetsAt": 1796637600, "status": "allowed" }
            } } }));
        let limits = updates.iter().find_map(|u| match u {
            AgentUpdate::RateLimits {
                five_hour_pct,
                five_hour_window_minutes,
                seven_day_pct,
                seven_day_resets_at,
                seven_day_window_minutes,
                ..
            } => Some((
                *five_hour_pct,
                *five_hour_window_minutes,
                *seven_day_pct,
                *seven_day_resets_at,
                *seven_day_window_minutes,
            )),
            _ => None,
        });
        let (five, five_minutes, seven, seven_resets, seven_minutes) =
            limits.expect("a rate limit reading");
        assert!(five.is_some_and(|p| (p - 99.0).abs() < 1e-9), "{five:?}");
        assert_eq!(five_minutes, Some(CLAUDE_FIVE_HOUR_WINDOW_MINUTES));
        assert!(seven.is_some_and(|p| (p - 33.0).abs() < 1e-9), "{seven:?}");
        assert_eq!(seven_resets, Some(1796637600));
        assert_eq!(seven_minutes, Some(CLAUDE_SEVEN_DAY_WINDOW_MINUTES));
        assert!(updates.iter().any(|u| matches!(u,
            AgentUpdate::RateLimitStatus { warning: Some(w), .. } if w.contains("99%"))));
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
    fn unknown_event_is_ignored() {
        assert!(t(json!({ "type": "tool_progress", "x": 1 })).is_empty());
        assert!(t(json!({ "type": "system", "subtype": "hook_started" })).is_empty());
    }
}
