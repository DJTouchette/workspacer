//! Pure Agent Client Protocol logic, shared by every ACP preset: version
//! negotiation, the agent's advertised capabilities, `session/update`
//! translation, permission requests, model and mode catalogs, and the
//! notices a turn's `stopReason` earns. Nothing here does I/O; the live loop
//! is [`super::driver`].
//!
//! Wire shapes follow the ACP schema (protocol version 1). Antigravity's
//! extensions (`configOptions`, `usage_update`, `session_info_update`) are
//! understood here too, because a generic agent may send the same shapes.

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

use crate::providers::{AgentUpdate, ModelInfo};
use crate::session::conversation::changed_files::{absolute, changed_files, is_absolute, Changed};
use crate::session::conversation::FileChange;
use crate::session::slash_commands::{from_acp_commands, SlashCommand};
use crate::session::state::{Plan, PlanStatus, PlanStep};
use crate::session::store::{ManagedDecision, ManagedPrompt};

/// The one ACP protocol version this client speaks.
pub const PROTOCOL_VERSION: u64 = 1;

/// What Workspacer offers the agent. No file-system or terminal methods: the
/// agent runs its own tools in its own process.
pub fn client_capabilities() -> Value {
    json!({
        "fs": { "readTextFile": false, "writeTextFile": false },
        "terminal": false,
    })
}

/// `initialize`'s params.
pub fn initialize_params() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "clientCapabilities": client_capabilities(),
        "clientInfo": { "name": "workspacer", "version": env!("CARGO_PKG_VERSION") },
    })
}

/// The protocol version the agent answered `initialize` with. An agent that
/// names none is taken to speak version 1; any other version is refused with
/// an error naming it.
pub fn negotiate_version(result: &Value) -> Result<u64, String> {
    match result.get("protocolVersion") {
        None | Some(Value::Null) => Ok(PROTOCOL_VERSION),
        Some(version) if version.as_u64() == Some(PROTOCOL_VERSION) => Ok(PROTOCOL_VERSION),
        Some(version) => Err(format!(
            "the agent speaks ACP protocol version {version}; Workspacer speaks version {PROTOCOL_VERSION}"
        )),
    }
}

/// What an agent advertised in its `initialize` result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentCaps {
    /// `agentCapabilities.loadSession`: `session/load` replays a session.
    pub load_session: bool,
    /// `agentCapabilities.sessionCapabilities.resume`: `session/resume`
    /// continues a session without replaying it.
    pub resume_session: bool,
    /// `agentCapabilities.sessionCapabilities.close`: `session/close`.
    pub close_session: bool,
    /// `agentCapabilities.mcpCapabilities.http`: HTTP MCP servers.
    pub mcp_http: bool,
    /// `agentCapabilities.promptCapabilities.image`: inline image blocks.
    pub images: bool,
}

impl AgentCaps {
    pub fn from_initialize(result: &Value) -> Self {
        let caps = result.get("agentCapabilities").unwrap_or(&Value::Null);
        let advertised = |pointer: &str| {
            caps.pointer(pointer)
                .is_some_and(|v| !v.is_null() && *v != Value::Bool(false))
        };
        AgentCaps {
            load_session: caps.get("loadSession") == Some(&Value::Bool(true)),
            resume_session: advertised("/sessionCapabilities/resume"),
            close_session: advertised("/sessionCapabilities/close"),
            mcp_http: caps.pointer("/mcpCapabilities/http") == Some(&Value::Bool(true)),
            images: caps.pointer("/promptCapabilities/image") == Some(&Value::Bool(true)),
        }
    }

    /// How this agent continues an earlier session, if it can.
    pub fn resume_method(&self) -> Option<&'static str> {
        if self.load_session {
            Some("session/load")
        } else if self.resume_session {
            Some("session/resume")
        } else {
            None
        }
    }
}

// ── JSON-RPC envelopes ───────────────────────────────────────────────────────

pub fn request(id: u64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

pub fn notification(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": method, "params": params })
}

/// Our answer to one of the agent's requests.
pub fn reply(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

pub fn error_reply(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// `session/cancel`: a notification, never a request.
pub fn cancel(acp_session: &str) -> Value {
    notification("session/cancel", json!({ "sessionId": acp_session }))
}

pub fn format_rpc_error(err: &Value) -> String {
    let msg = err
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("ACP error");
    if let Some(data) = err
        .get("data")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        format!("{msg}: {data}")
    } else {
        msg.to_owned()
    }
}

// ── Pure translation ─────────────────────────────────────────────────────────

/// Per-session translation state for deduplicating tool cards and scoping
/// streamed thought/reasoning blocks.
#[derive(Debug, Default)]
pub struct TranslateState {
    /// The model the agent reported last. Never seeded from the launch
    /// request: comparing the two is how the driver knows to switch.
    pub current_model: Option<String>,
    pub last_context_tokens: Option<u64>,
    /// Ordered ACP `toolCallId`s of `invoke_subagent` calls, used to anchor
    /// discovered subagent rows onto their spawning tool card in the UI.
    pub subagent_tool_ids: Vec<String>,
    /// Prefix of reasoning block ids (`acp-thought` when unset).
    pub thought_prefix: Option<&'static str>,
    /// The session's cumulative USD cost as the agent last reported it.
    pub reported_cost_usd: f64,
    /// What the session had cost when it was resumed, until the agent reports
    /// a total: that one counts on from here, or anew when it is lower.
    pub earlier_cost_usd: Option<f64>,
    pub(crate) thought_seq: u64,
    pub(crate) active_thought_id: Option<String>,
    pub(crate) turn: u64,
    pub(crate) calls: HashMap<String, Call>,
    /// Calls the agent announced before it had their input, id and name. Most
    /// follow with it at once, so the chat gets them then, or with whatever
    /// comes first (see [`Self::show_held`]).
    pub(crate) held: Vec<(String, String)>,
    /// Calls that were shown without their input, id and name.
    pub(crate) bare: Vec<(String, String)>,
}

/// The latest tool call under one of the agent's `toolCallId`s. Some agents
/// use an id again in a later turn.
#[derive(Debug, Clone, Default)]
pub(crate) struct Call {
    turn: u64,
    /// How many calls had this id.
    uses: u32,
    done: bool,
    /// Until the call is over, or long forgotten by its agent.
    files: Option<CallFiles>,
}

/// What a running call says about the files it is for. Of a diff only what it
/// does is kept, not its text.
#[derive(Debug, Clone, Default)]
struct CallFiles {
    /// The call as the chat has it.
    name: String,
    input: Value,
    kind: String,
    locations: Vec<String>,
    diffs: Vec<Changed>,
}

impl CallFiles {
    /// `said`: the call, an update of it, or the question about it. One that
    /// leaves something out does not take it back.
    fn note(&mut self, said: &Value) {
        if let Some(kind) = said["kind"].as_str() {
            self.kind = kind.to_owned();
        }
        let list = |key: &str| said[key].as_array().into_iter().flatten();
        let locations: Vec<_> = list("locations")
            .filter_map(|location| Some(location["path"].as_str()?.to_owned()))
            .collect();
        if !locations.is_empty() {
            self.locations = locations;
        }
        let diffs: Vec<_> = list("content").filter_map(of_diff).collect();
        if !diffs.is_empty() {
            self.diffs = diffs;
        }
    }

    /// The files that the call changed, now that it `ended` well with `result`.
    /// None if its name and input tell: the chat adds those by itself.
    fn changed(self, ended: &Value, result: &str) -> Vec<Changed> {
        let looks = ["read", "search", "think", "fetch", "switch_mode"];
        if looks.contains(&self.kind.as_str())
            || !changed_files(&self.name, &self.input, (result, false), None).is_empty()
        {
            return Vec::new();
        }
        // OpenCode's own word, for a patch and for a write.
        let metadata = &ended["rawOutput"]["metadata"];
        let listed = metadata["files"].as_array().into_iter().flatten();
        let mut found: Vec<_> = listed.filter_map(of_opencode).collect();
        if found.is_empty() {
            found = self.diffs;
        }
        if found.is_empty() && ["edit", "delete", "move"].contains(&self.kind.as_str()) {
            let locations = self.locations.into_iter();
            found = locations
                .map(|path| Changed::new(path, FileChange::Unknown))
                .collect();
        }
        // Claude's diff for a whole file shows none that was there before. Its
        // result says it.
        let tool = ended["_meta"]["claudeCode"]["toolName"].as_str();
        if tool == Some("Write")
            && (result.contains("has been updated")
                || ended["rawOutput"].to_string().contains("has been updated"))
        {
            for file in &mut found {
                file.change = FileChange::Modified;
            }
        }
        let mut files: Vec<Changed> = Vec::new();
        // The protocol wants whole paths. Gemini has bare names in a replay,
        // without their folder.
        for mut file in found.into_iter().filter(|file| is_absolute(&file.path)) {
            file.path = absolute(&file.path, None);
            if self.kind == "delete" {
                file.change = FileChange::Deleted;
            } else if file.change == FileChange::Unknown {
                file.change = match metadata["exists"].as_bool() {
                    Some(true) => FileChange::Modified,
                    Some(false) => FileChange::Added,
                    None => FileChange::Unknown,
                };
            }
            // A file can have a diff for each place in it.
            match files.iter_mut().find(|other| other.path == file.path) {
                Some(other) if other.change == FileChange::Unknown => *other = file,
                Some(_) => {}
                None => files.push(file),
            }
        }
        files
    }
}

fn of_diff(content: &Value) -> Option<Changed> {
    if content["type"] != "diff" {
        return None;
    }
    let change = match (content["_meta"]["kind"].as_str(), &content["oldText"]) {
        (Some("add"), _) => FileChange::Added,
        (Some("modify"), _) => FileChange::Modified,
        (Some("delete"), _) => FileChange::Deleted,
        // From where, it does not say.
        (Some("move"), _) => FileChange::Unknown,
        (_, Value::Null) => FileChange::Added,
        // A new file to some, an empty one to others.
        (_, Value::String(old)) if old.is_empty() => FileChange::Unknown,
        _ => FileChange::Modified,
    };
    Some(Changed::new(content["path"].as_str()?, change))
}

fn of_opencode(file: &Value) -> Option<Changed> {
    let path = file["filePath"].as_str()?;
    let change = match (file["type"].as_str(), file["movePath"].as_str()) {
        (Some("move"), Some(to)) => {
            return Some(Changed {
                path: to.to_owned(),
                old_path: Some(path.to_owned()),
                change: FileChange::Renamed,
            })
        }
        (Some("add"), _) => FileChange::Added,
        (Some("update"), _) => FileChange::Modified,
        (Some("delete"), _) => FileChange::Deleted,
        _ => FileChange::Unknown,
    };
    Some(Changed::new(path, change))
}

/// What the chat calls the `uses`th call under `id`.
fn chat_call_id(id: &str, uses: u32) -> String {
    if uses <= 1 {
        id.to_owned()
    } else {
        format!("{id}#{uses}")
    }
}

impl TranslateState {
    pub fn with_thought_prefix(prefix: &'static str) -> Self {
        TranslateState {
            thought_prefix: Some(prefix),
            ..Default::default()
        }
    }

    fn next_thought_id(&mut self) -> String {
        if let Some(id) = &self.active_thought_id {
            return id.clone();
        }
        self.thought_seq += 1;
        let id = format!(
            "{}-{}",
            self.thought_prefix.unwrap_or("acp-thought"),
            self.thought_seq
        );
        self.active_thought_id = Some(id.clone());
        id
    }

    pub fn close_thought_block(&mut self) {
        self.active_thought_id = None;
    }

    /// The agent was sent a message.
    pub fn begin_turn(&mut self) {
        self.close_thought_block();
        self.turn += 1;
        // A call may run on into the next turn. One that ran longer was
        // stopped, and nobody said so.
        for call in self.calls.values_mut() {
            if call.turn + 1 < self.turn {
                call.files = None;
            }
        }
    }

    /// Show the call the chat knows as `id` with `input`, if the chat lacks
    /// either. `runs`: also without a known input.
    fn show_call(&mut self, id: &str, input: Value, runs: bool) -> Option<AgentUpdate> {
        let known = !crate::session::conversation::says_nothing(&input);
        let waits = |calls: &[(String, String)]| calls.iter().position(|(call, _)| call == id);
        let (id, name) = if let Some(at) = waits(&self.held).filter(|_| known || runs) {
            self.held.remove(at)
        } else {
            self.bare.remove(waits(&self.bare).filter(|_| known)?)
        };
        if !known {
            self.bare.push((id.clone(), name.clone()));
        }
        Some(AgentUpdate::ToolUse { id, name, input })
    }

    /// The agent asks about `tool_call`: the call it means is shown first.
    pub fn show_asking(&mut self, tool_call: &Value) -> Option<AgentUpdate> {
        let of_agent = tool_call.get("toolCallId")?.as_str()?;
        let id = self.call_asking(of_agent);
        let shown = self.show_call(&id, extract_tool_input(tool_call), true);
        self.note_files(of_agent, tool_call, shown.as_ref());
        shown
    }

    /// Keep what `said` tells of the files of the running call `id`, and the
    /// input it was `shown` with.
    fn note_files(&mut self, id: &str, said: &Value, shown: Option<&AgentUpdate>) {
        let call = self.calls.get_mut(id);
        if let Some(files) = call.and_then(|call| call.files.as_mut()) {
            files.note(said);
            if let Some(AgentUpdate::ToolUse { input, .. }) = shown {
                files.input = input.clone();
            }
        }
    }

    /// Show the calls that still wait for their input as they are: something
    /// comes after them, the turn is over, or they waited long enough.
    pub fn show_held(&mut self) -> Vec<AgentUpdate> {
        let held = std::mem::take(&mut self.held);
        self.bare.extend(held.iter().cloned());
        held.into_iter()
            .map(|(id, name)| AgentUpdate::ToolUse {
                id,
                name,
                input: json!({}),
            })
            .collect()
    }

    /// The id the chat knows the call by that a permission request names. The
    /// request may come before the call itself.
    pub fn call_asking(&self, id: &str) -> String {
        match self.calls.get(id) {
            Some(call) if call.done && call.turn < self.turn => chat_call_id(id, call.uses + 1),
            Some(call) => chat_call_id(id, call.uses),
            None => id.to_owned(),
        }
    }
}

/// Extract text from an ACP `content` payload (either `{type:"text", text:"..."}`
/// or an array of content blocks).
pub fn extract_content_text(content: &Value) -> String {
    match content {
        Value::Object(map) => map
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        Value::String(s) => s.clone(),
        _ => String::new(),
    }
}

pub fn extract_tool_input(update: &Value) -> Value {
    if let Some(raw) = update.get("rawInput").filter(|v| !v.is_null()) {
        return raw.clone();
    }
    if let Some(args) = update.get("args").filter(|v| !v.is_null()) {
        return args.clone();
    }
    json!({})
}

pub fn extract_tool_output(update: &Value) -> String {
    if let Some(raw) = update.get("rawOutput").filter(|v| !v.is_null()) {
        if let Some(s) = raw.as_str() {
            return s.to_owned();
        }
        for key in ["output", "error", "content"] {
            if let Some(s) = raw.get(key).and_then(Value::as_str) {
                return s.to_owned();
            }
        }
        return raw.to_string();
    }
    if let Some(content) = update.get("content").filter(|v| !v.is_null()) {
        // ACP `tool_call_update.content` may be `[{type:"content", content:{type:"text", text:"..."}}]`
        if let Some(arr) = content.as_array() {
            let parts: Vec<String> = arr
                .iter()
                .filter_map(|entry| {
                    if let Some(inner) = entry.get("content") {
                        let t = extract_content_text(inner);
                        if !t.is_empty() {
                            return Some(t);
                        }
                    }
                    let t = extract_content_text(entry);
                    (!t.is_empty()).then_some(t)
                })
                .collect();
            if !parts.is_empty() {
                return parts.join("\n");
            }
        }
        let text = extract_content_text(content);
        if !text.is_empty() {
            return text;
        }
    }
    String::new()
}

/// Metadata side-effects observed on a `session/update` notification that
/// update session state outside the `AgentUpdate` enum (such as observed
/// permission mode or session title).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct UpdateMeta {
    /// The agent's own mode id (not yet mapped to Workspacer's spelling).
    pub observed_mode: Option<String>,
    pub title: Option<String>,
    pub model: Option<String>,
    pub slash_commands: Option<Vec<SlashCommand>>,
}

/// Translate one ACP `session/update` payload (`params.update`) into
/// [`AgentUpdate`]s and side-effect metadata.
pub fn translate_update(
    update: &Value,
    state: &mut TranslateState,
    replaying: bool,
) -> (Vec<AgentUpdate>, UpdateMeta) {
    let mut out = Vec::new();
    let mut meta = UpdateMeta::default();
    let kind = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or("");

    match kind {
        "agent_message_chunk" => {
            state.close_thought_block();
            let text = update
                .get("content")
                .map(extract_content_text)
                .unwrap_or_default();
            if !text.is_empty() {
                if !replaying {
                    out.push(AgentUpdate::Busy);
                }
                out.extend(state.show_held());
                out.push(AgentUpdate::AssistantText(text));
            }
        }
        "agent_thought_chunk" => {
            let text = update
                .get("content")
                .map(extract_content_text)
                .unwrap_or_default();
            if !text.is_empty() {
                if !replaying {
                    out.push(AgentUpdate::Busy);
                }
                let item_id = state.next_thought_id();
                out.extend(state.show_held());
                out.push(AgentUpdate::Reasoning { item_id, text });
            }
        }
        "user_message_chunk" => {
            state.close_thought_block();
            // Live user prompts are recorded immediately when sent;
            // `user_message_chunk` only arrives during `session/load` replay.
            if replaying {
                state.begin_turn();
                let text = update
                    .get("content")
                    .map(extract_content_text)
                    .unwrap_or_default();
                if !text.is_empty() {
                    out.push(AgentUpdate::UserText(text));
                }
            }
        }
        "tool_call" | "tool_call_update" => {
            state.close_thought_block();
            let id = update
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            if !id.is_empty() {
                if !replaying {
                    out.push(AgentUpdate::Busy);
                }
                let of_agent = id.clone();
                let status = update.get("status").and_then(Value::as_str).unwrap_or("");
                let turn = state.turn;
                let call = state.calls.entry(id.clone()).or_default();
                let starts = kind == "tool_call"
                    || (call.done && matches!(status, "pending" | "in_progress"));
                let is_new = call.uses == 0 || (starts && call.turn < turn);
                if is_new {
                    *call = Call {
                        turn,
                        uses: call.uses + 1,
                        done: false,
                        files: None,
                    };
                }
                let id = chat_call_id(&id, call.uses);
                let ends = matches!(status, "completed" | "failed") && !call.done;
                call.done |= ends;
                if is_new {
                    let name = update
                        .get("name")
                        .and_then(Value::as_str)
                        .or_else(|| update.get("title").and_then(Value::as_str))
                        .or_else(|| update.get("kind").and_then(Value::as_str))
                        .unwrap_or("tool")
                        .to_owned();
                    if name.eq_ignore_ascii_case("invoke_subagent") {
                        state.subagent_tool_ids.push(id.clone());
                    }
                    call.files = Some(CallFiles {
                        name: name.clone(),
                        ..CallFiles::default()
                    });
                    state.held.push((id.clone(), name));
                }
                let runs = !matches!(status, "" | "pending");
                let shown = state.show_call(&id, extract_tool_input(update), runs);
                state.note_files(&of_agent, update, shown.as_ref());
                out.extend(shown);
                if ends {
                    let content = extract_tool_output(update);
                    let is_error = status == "failed";
                    let call = state.calls.get_mut(&of_agent);
                    let files = call.and_then(|call| call.files.take());
                    let files = files.filter(|_| !is_error);
                    let files = files.map_or(Vec::new(), |files| files.changed(update, &content));
                    out.push(AgentUpdate::ToolResult {
                        tool_use_id: id.clone(),
                        content,
                        is_error,
                    });
                    if !files.is_empty() {
                        out.push(AgentUpdate::Files {
                            tool_use_id: id,
                            files,
                        });
                    }
                }
            }
        }
        "plan" => {
            if let Some(entries) = update.get("entries").and_then(Value::as_array) {
                let steps: Vec<PlanStep> = entries
                    .iter()
                    .filter_map(|entry| {
                        let content = entry
                            .get("content")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())?
                            .to_owned();
                        let status = entry
                            .get("status")
                            .and_then(Value::as_str)
                            .map(PlanStatus::from_wire)
                            .unwrap_or(PlanStatus::Pending);
                        Some(PlanStep {
                            content,
                            status,
                            active_form: None,
                        })
                    })
                    .collect();
                if !steps.is_empty() {
                    out.extend(state.show_held());
                    out.push(AgentUpdate::Plan(Plan {
                        steps,
                        updated_at: None,
                    }));
                }
            }
        }
        "usage_update" => {
            let used = update.get("used").and_then(Value::as_u64);
            let size = update
                .get("size")
                .and_then(Value::as_u64)
                .filter(|s| *s > 0);
            if let Some(u) = used {
                state.last_context_tokens = Some(u);
            }
            // `cost` is the session's running total; the accumulator adds,
            // so hand it only what is new. Any currency but USD is unknown.
            let cost = update
                .get("cost")
                .filter(|c| {
                    c.get("currency")
                        .and_then(Value::as_str)
                        .is_some_and(|cur| cur.eq_ignore_ascii_case("USD"))
                })
                .and_then(|c| c.get("amount"))
                .and_then(Value::as_f64)
                .filter(|amount| amount.is_finite() && *amount >= 0.0)
                .map(|total| {
                    let earlier = state.earlier_cost_usd.take();
                    if let Some(earlier) = earlier.filter(|earlier| *earlier <= total) {
                        state.reported_cost_usd = earlier;
                    }
                    let delta = (total - state.reported_cost_usd).max(0.0);
                    state.reported_cost_usd = state.reported_cost_usd.max(total);
                    delta
                });
            if used.is_some() || size.is_some() || cost.is_some() {
                out.push(AgentUpdate::Usage {
                    model: state.current_model.clone(),
                    input_tokens: None,
                    output_tokens: None,
                    cached_input_tokens: None,
                    cost_usd: cost,
                    context_tokens: used,
                    context_window: size,
                });
            }
        }
        "available_commands_update" => {
            meta.slash_commands = Some(from_acp_commands(update));
        }
        "current_mode_update" => {
            if let Some(mode_id) = update
                .get("currentModeId")
                .or_else(|| update.get("modeId"))
                .and_then(Value::as_str)
            {
                meta.observed_mode = Some(mode_id.to_owned());
            }
        }
        "config_option_update" => {
            if let Some(options) = update.get("configOptions").and_then(Value::as_array) {
                observe_config_options(options, state, &mut out, &mut meta);
            }
        }
        "session_info_update" => {
            if let Some(title) = update
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                meta.title = Some(title.to_owned());
            }
        }
        _ => {}
    }

    (out, meta)
}

/// A model the agent now runs, for the status line.
pub fn model_update(model: &str) -> AgentUpdate {
    AgentUpdate::Usage {
        model: Some(model.to_owned()),
        input_tokens: None,
        output_tokens: None,
        cached_input_tokens: None,
        cost_usd: None,
        context_tokens: None,
        context_window: None,
    }
}

/// Fold `configOptions` (`model`, `thought_level`, `mode`) into the state.
pub fn observe_config_options(
    options: &[Value],
    state: &mut TranslateState,
    out: &mut Vec<AgentUpdate>,
    meta: &mut UpdateMeta,
) {
    for opt in options {
        let id = opt.get("id").and_then(Value::as_str).unwrap_or("");
        let val = opt
            .get("currentValue")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match (id, val) {
            ("model", Some(model)) => {
                state.current_model = Some(model.to_owned());
                meta.model = Some(model.to_owned());
                out.push(model_update(model));
            }
            ("thought_level", Some(effort)) => {
                out.push(AgentUpdate::Effort(effort.to_owned()));
            }
            ("mode", Some(mode)) => {
                meta.observed_mode = Some(mode.to_owned());
            }
            _ => {}
        }
    }
}

/// Extract per-turn token usage from a `session/prompt` JSON-RPC result.
pub fn extract_prompt_usage(result: &Value, current_model: Option<&str>) -> Option<AgentUpdate> {
    let usage = result.get("usage")?;
    let input = usage.get("inputTokens").and_then(Value::as_u64);
    let output = usage.get("outputTokens").and_then(Value::as_u64);
    let cached = usage.get("cachedReadTokens").and_then(Value::as_u64);
    let thought = usage
        .get("thoughtTokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total_output = output.map(|o| o.saturating_add(thought));
    if input.is_none() && total_output.is_none() && cached.is_none() {
        return None;
    }
    Some(AgentUpdate::Usage {
        model: current_model.map(str::to_owned),
        input_tokens: input,
        output_tokens: total_output,
        cached_input_tokens: cached,
        cost_usd: None,
        context_tokens: None,
        context_window: None,
    })
}

/// The prompt blocks for one message. Images go inline when the agent takes
/// them (`inline_images`); otherwise, and for any image without data, they
/// become `[Image: <path>]` markers in the text.
pub fn build_prompt_blocks(prompt: &ManagedPrompt, text: &str, inline_images: bool) -> Vec<Value> {
    let mut blocks = Vec::new();
    let mut markers = Vec::new();
    for img in &prompt.images {
        if inline_images && !img.data.is_empty() && !img.media_type.is_empty() {
            blocks.push(json!({
                "type": "image",
                "mimeType": img.media_type,
                "data": img.data,
            }));
        } else {
            markers.push(img.clone());
        }
    }
    let text = crate::session::images::with_markers(text.to_owned(), &markers);
    if !text.is_empty() || blocks.is_empty() {
        blocks.push(json!({ "type": "text", "text": text }));
    }
    blocks
}

// ── Permission requests ──────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct AcpPermOption {
    pub option_id: String,
    pub name: String,
    pub kind: String,
}

/// A `session/request_permission` waiting for the user's decision.
#[derive(Debug, Clone)]
pub struct ParkedPermission {
    pub rpc_id: Value,
    pub pending_id: String,
    pub tool: Option<String>,
    pub summary: Option<String>,
    pub raw: Value,
    pub options: Vec<AcpPermOption>,
    /// Mapping from `always_options[].id` (`"<pending_id>:<index>"`) to ACP `optionId`.
    pub always_map: Vec<(String, String)>,
}

impl ParkedPermission {
    /// The card this request shows.
    pub fn card(&self) -> AgentUpdate {
        AgentUpdate::PermissionPending {
            id: Some(self.pending_id.clone()),
            tool: self.tool.clone(),
            summary: self.summary.clone(),
            raw: self.raw.clone(),
        }
    }
}

pub fn parse_permission_request(rpc_id: Value, params: &Value) -> ParkedPermission {
    let pending_id = match &rpc_id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let tool_call = params.get("toolCall").unwrap_or(&Value::Null);
    let tool = tool_call
        .get("name")
        .and_then(Value::as_str)
        .or_else(|| tool_call.get("kind").and_then(Value::as_str))
        .map(str::to_owned);
    let summary = tool_call
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let tool_input = extract_tool_input(tool_call);

    let options: Vec<AcpPermOption> = params
        .get("options")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|o| {
                    let option_id = o.get("optionId").and_then(Value::as_str)?.to_owned();
                    let name = o
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(&option_id)
                        .to_owned();
                    let kind = o
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    Some(AcpPermOption {
                        option_id,
                        name,
                        kind,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let mut always_options = Vec::new();
    let mut always_map = Vec::new();
    for opt in options.iter().filter(|o| o.kind == "allow_always") {
        let idx = always_options.len();
        let id = format!("{pending_id}:{idx}");
        always_options.push(json!({
            "id": id,
            "label": opt.name,
            "scope": "session",
            "kind": "allow_always",
        }));
        always_map.push((id, opt.option_id.clone()));
    }

    let raw = json!({
        "pending_id": pending_id,
        "tool_use_id": tool_call.get("toolCallId"),
        "tool_name": tool,
        "tool_input": tool_input,
        "title": summary,
        "always_options": always_options,
    });

    ParkedPermission {
        rpc_id,
        pending_id,
        tool,
        summary,
        raw,
        options,
        always_map,
    }
}

/// The `outcome` for a decision: `{outcome:"selected", optionId}`, or
/// `{outcome:"cancelled"}` when no option fits. Approving picks the
/// one-time option only: an agent that offers none is answered cancelled
/// (the driver says so), never with a standing "always" grant or whatever
/// option happens to come first.
pub fn permission_outcome(perm: &ParkedPermission, decision: &ManagedDecision) -> Value {
    if decision.approve {
        if let Some(always_id) = decision.always_option.as_deref() {
            if let Some((_, opt_id)) = perm.always_map.iter().find(|(id, _)| id == always_id) {
                return json!({ "outcome": "selected", "optionId": opt_id });
            }
        }
        let chosen = perm.options.iter().find(|o| o.kind == "allow_once");
        match chosen {
            Some(opt) => json!({ "outcome": "selected", "optionId": opt.option_id }),
            None => cancelled_outcome(),
        }
    } else {
        let chosen = perm
            .options
            .iter()
            .find(|o| o.kind == "reject_once")
            .or_else(|| perm.options.iter().find(|o| o.kind == "reject_always"));
        match chosen {
            Some(opt) => json!({ "outcome": "selected", "optionId": opt.option_id }),
            None => cancelled_outcome(),
        }
    }
}

pub fn cancelled_outcome() -> Value {
    json!({ "outcome": "cancelled" })
}

/// An approval that had to be answered cancelled: the agent offered no
/// one-time option for it.
pub fn approval_unanswerable(decision: &ManagedDecision, outcome: &Value) -> bool {
    decision.approve && *outcome == cancelled_outcome()
}

/// The JSON-RPC answer to a permission request: `{result:{outcome:…}}`.
pub fn permission_reply(perm: &ParkedPermission, outcome: Value) -> Value {
    reply(&perm.rpc_id, json!({ "outcome": outcome }))
}

// ── Model catalogs ───────────────────────────────────────────────────────────

/// Known effort suffixes appended to Antigravity `availableModels` IDs.
pub const EFFORT_SUFFIXES: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Parse `session/new`'s result into Workspacer's [`ModelInfo`] catalog.
///
/// Prefers `configOptions[id="model"]` (clean base model families) enriched
/// with per-model `effort_levels` derived from `models.availableModels`
/// (`<base>-<effort>` entries) and `default_effort` from
/// `configOptions[id="thought_level"]`. Falls back to `models.availableModels`
/// directly if `configOptions` omits the model selector. Empty when the
/// agent reports neither.
pub fn parse_acp_models(result: &Value) -> Vec<ModelInfo> {
    let available: Vec<(&str, &str)> = result
        .get("models")
        .and_then(|m| m.get("availableModels"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|row| {
                    let id = row.get("modelId").and_then(Value::as_str)?.trim();
                    if id.is_empty() {
                        return None;
                    }
                    let name = row
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(id);
                    Some((id, name))
                })
                .collect()
        })
        .unwrap_or_default();

    let available_ids: HashSet<&str> = available.iter().map(|(id, _)| *id).collect();
    let model_opt = config_option(result, "model");
    let current_thought = config_option(result, "thought_level")
        .and_then(|o| o.get("currentValue").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    if let Some(options) = model_opt
        .and_then(|o| o.get("options"))
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
    {
        let current_model = model_opt
            .and_then(|o| o.get("currentValue").and_then(Value::as_str))
            .unwrap_or("");
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for opt in options {
            let Some(id) = opt
                .get("value")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if !seen.insert(id.to_owned()) {
                continue;
            }
            let label = opt
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id)
                .to_owned();
            let is_default = id == current_model;
            let effort_levels: Vec<String> = EFFORT_SUFFIXES
                .iter()
                .filter(|suffix| available_ids.contains(format!("{id}-{suffix}").as_str()))
                .map(|s| (*s).to_owned())
                .collect();
            let default_effort = if is_default {
                current_thought
                    .as_ref()
                    .filter(|e| effort_levels.iter().any(|l| l == *e))
                    .cloned()
            } else {
                None
            };
            out.push(ModelInfo {
                id: id.to_owned(),
                label,
                default: is_default,
                effort_levels,
                default_effort,
                default_context_window: None,
                max_context_window: None,
                effective_context_window_percent: None,
            });
        }
        if !out.is_empty() {
            return out;
        }
    }

    // Fallback: flat list from `models.availableModels`.
    let current_id = result
        .get("models")
        .and_then(|m| m.get("currentModelId"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut seen = HashSet::new();
    available
        .into_iter()
        .filter(|(id, _)| seen.insert((*id).to_owned()))
        .map(|(id, name)| ModelInfo {
            id: id.to_owned(),
            label: name.to_owned(),
            default: id == current_id,
            effort_levels: Vec::new(),
            default_effort: None,
            default_context_window: None,
            max_context_window: None,
            effective_context_window_percent: None,
        })
        .collect()
}

fn config_option<'a>(result: &'a Value, id: &str) -> Option<&'a Value> {
    result
        .get("configOptions")
        .and_then(Value::as_array)?
        .iter()
        .find(|o| o.get("id").and_then(Value::as_str) == Some(id))
}

/// The model the agent runs, as a session result reports it:
/// `configOptions[id="model"].currentValue`, else `models.currentModelId`.
pub fn current_model(result: &Value) -> Option<String> {
    config_option(result, "model")
        .and_then(|o| o.get("currentValue"))
        .or_else(|| result.pointer("/models/currentModelId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The values a session result's `configOptions[id="model"]` offers.
pub fn model_option_values(result: &Value) -> HashSet<String> {
    config_option(result, "model")
        .and_then(|o| o.get("options").and_then(Value::as_array))
        .map(|opts| {
            opts.iter()
                .filter_map(|o| o.get("value").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Split a compound Antigravity model ID like `"gemini-4-neon-xhigh"` into
/// `("gemini-4-neon", "xhigh")` when it ends with a known effort suffix.
pub fn split_compound_model(model: &str) -> Option<(&str, &str)> {
    for suffix in EFFORT_SUFFIXES {
        let needle = format!("-{suffix}");
        if let Some(base) = model.strip_suffix(&needle) {
            if !base.is_empty() {
                return Some((base, suffix));
            }
        }
    }
    None
}

/// How the agent takes a model choice.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ModelChannel {
    /// `session/set_config_option {configId:"model"}`.
    ConfigOption,
    /// `session/set_model {modelId}`.
    SetModel,
    /// The agent offered no model choice.
    #[default]
    None,
}

/// The switches a session result offers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Channels {
    pub model: ModelChannel,
    /// `configOptions[id="thought_level"]`: reasoning effort.
    pub effort: bool,
}

/// Which switches the agent offered in a `session/new`, `session/load` or
/// `session/resume` result.
pub fn model_channels(result: &Value) -> Channels {
    let model = if config_option(result, "model").is_some() {
        ModelChannel::ConfigOption
    } else if result.get("models").is_some_and(|m| !m.is_null()) {
        ModelChannel::SetModel
    } else {
        ModelChannel::None
    };
    Channels {
        model,
        effort: config_option(result, "thought_level").is_some(),
    }
}

/// The request that selects `model` over `channel`.
pub fn model_request(
    channel: ModelChannel,
    acp_session: &str,
    model: &str,
) -> Option<(&'static str, Value)> {
    match channel {
        ModelChannel::ConfigOption => Some((
            "session/set_config_option",
            json!({ "sessionId": acp_session, "configId": "model", "value": model }),
        )),
        ModelChannel::SetModel => Some((
            "session/set_model",
            json!({ "sessionId": acp_session, "modelId": model }),
        )),
        ModelChannel::None => None,
    }
}

pub fn effort_request(acp_session: &str, effort: &str) -> (&'static str, Value) {
    (
        "session/set_config_option",
        json!({ "sessionId": acp_session, "configId": "thought_level", "value": effort }),
    )
}

// ── Modes ────────────────────────────────────────────────────────────────────

/// One mode the agent advertised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeInfo {
    pub id: String,
    pub name: String,
}

/// The agent's modes: what it offers, what it started in, and what it runs
/// now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModeCatalog {
    pub available: Vec<ModeInfo>,
    /// The mode the session started in, as the agent reported it.
    pub initial: Option<String>,
    /// The mode it runs now, tracked from replies and `current_mode_update`.
    pub current: Option<String>,
}

impl ModeCatalog {
    /// Read `modes` (`availableModes`, `currentModeId`) from a session
    /// result, falling back to `configOptions[id="mode"]`.
    pub fn from_session(result: &Value) -> Self {
        let mut available: Vec<ModeInfo> = result
            .pointer("/modes/availableModes")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| {
                        let id = m.get("id").and_then(Value::as_str)?.trim();
                        (!id.is_empty()).then(|| ModeInfo {
                            id: id.to_owned(),
                            name: m
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or(id)
                                .to_owned(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mode_opt = config_option(result, "mode");
        if available.is_empty() {
            if let Some(options) = mode_opt
                .and_then(|o| o.get("options"))
                .and_then(Value::as_array)
            {
                available = options
                    .iter()
                    .filter_map(|o| {
                        let id = o.get("value").and_then(Value::as_str)?.trim();
                        (!id.is_empty()).then(|| ModeInfo {
                            id: id.to_owned(),
                            name: o
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or(id)
                                .to_owned(),
                        })
                    })
                    .collect();
            }
        }
        let current = result
            .pointer("/modes/currentModeId")
            .or_else(|| mode_opt.and_then(|o| o.get("currentValue")))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        ModeCatalog {
            available,
            initial: current.clone(),
            current,
        }
    }
}

/// Where a permission-mode switch lands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeTarget {
    /// The agent mode to select; `None` leaves the agent's mode as it is.
    pub acp_mode: Option<String>,
    /// Workspacer answers the agent's permission requests itself.
    pub yolo: bool,
    /// Workspacer's spelling of the mode, reported to the UI.
    pub canonical: String,
}

/// Workspacer's spelling of a requested permission mode.
pub fn canonical_mode(requested: &str) -> Option<&'static str> {
    match requested.trim() {
        "default" | "ask" => Some("default"),
        "acceptEdits" | "accept-edits" => Some("acceptEdits"),
        "auto" => Some("auto"),
        "plan" => Some("plan"),
        "bypassPermissions" | "yolo" => Some("bypassPermissions"),
        _ => None,
    }
}

/// The agent mode ids each Workspacer mode answers to, compared without case.
const MODE_ALIASES: [(&str, &[&str]); 5] = [
    ("default", &["default", "ask", "normal", "manual"]),
    (
        "acceptEdits",
        &[
            "acceptEdits",
            "accept-edits",
            "accept_edits",
            "edit",
            "edits",
        ],
    ),
    ("auto", &["auto", "agent"]),
    (
        "plan",
        &["plan", "architect", "read-only", "readonly", "read_only"],
    ),
    (
        "bypassPermissions",
        &[
            "bypassPermissions",
            "bypass",
            "yolo",
            "full-access",
            "full_access",
            "dangerous",
        ],
    ),
];

fn aliases(canonical: &str) -> &'static [&'static str] {
    MODE_ALIASES
        .iter()
        .find(|(name, _)| *name == canonical)
        .map(|(_, list)| *list)
        .unwrap_or(&[])
}

/// The advertised mode a Workspacer mode maps to: one whose id is the
/// requested spelling itself, else the first alias the agent offers.
fn advertised_mode<'a>(
    requested: &str,
    canonical: &str,
    catalog: &'a ModeCatalog,
) -> Option<&'a ModeInfo> {
    catalog
        .available
        .iter()
        .find(|m| m.id == requested.trim() || m.id == canonical)
        .or_else(|| {
            aliases(canonical).iter().find_map(|alias| {
                catalog
                    .available
                    .iter()
                    .find(|m| m.id.eq_ignore_ascii_case(alias))
            })
        })
}

/// Whether an agent mode id skips approvals.
fn is_bypass_mode(mode_id: &str) -> bool {
    aliases("bypassPermissions")
        .iter()
        .any(|alias| mode_id.eq_ignore_ascii_case(alias))
}

/// Where "Ask" goes on an agent with no `default`/`ask`/`normal`/`manual`
/// mode: back to the mode the session started in. `Ok(None)` when the agent
/// has no modes at all (nothing to change); an error when there is no way
/// back: the starting mode is unknown or itself skips approvals.
pub fn default_mode_fallback(catalog: &ModeCatalog, label: &str) -> Result<Option<String>, String> {
    if catalog.available.is_empty() {
        return Ok(None);
    }
    let restart = || {
        format!("{label} offers no mode that asks for approval; restart the session to ask again")
    };
    match catalog.initial.as_deref() {
        Some(initial) if !is_bypass_mode(initial) => Ok(Some(initial.to_owned())),
        _ => Err(restart()),
    }
}

/// Map a requested Workspacer permission mode onto a generic agent's
/// advertised modes, by alias or by advertised id.
pub fn resolve_mode(
    requested: &str,
    catalog: &ModeCatalog,
    label: &str,
) -> Result<ModeTarget, String> {
    let Some(canonical) = canonical_mode(requested).or_else(|| {
        // An advertised id the caller named directly.
        catalog
            .available
            .iter()
            .any(|m| m.id == requested.trim())
            .then_some("")
    }) else {
        return Err(format!("unsupported permission mode '{requested}'"));
    };
    if canonical.is_empty() {
        let id = requested.trim().to_owned();
        return Ok(ModeTarget {
            canonical: observed_mode(&id, false, catalog).to_owned(),
            yolo: is_bypass_mode(&id),
            acp_mode: Some(id),
        });
    }
    let found = advertised_mode(requested, canonical, catalog).map(|m| m.id.clone());
    match canonical {
        "default" => {
            let acp_mode = match found {
                Some(id) => Some(id),
                None => default_mode_fallback(catalog, label)?,
            };
            Ok(ModeTarget {
                acp_mode,
                yolo: false,
                canonical: canonical.to_owned(),
            })
        }
        // Without a mode of its own, Workspacer approves on the agent's behalf.
        "bypassPermissions" => Ok(ModeTarget {
            acp_mode: found,
            yolo: true,
            canonical: canonical.to_owned(),
        }),
        other => match found {
            Some(id) => Ok(ModeTarget {
                acp_mode: Some(id),
                yolo: false,
                canonical: other.to_owned(),
            }),
            None => Err(format!("{label} has no {other} mode")),
        },
    }
}

/// Workspacer's spelling of an agent mode id. With no `default` alias on
/// offer, the starting mode reads as `default`: it is where "Ask" goes.
pub fn observed_mode(mode_id: &str, yolo_live: bool, catalog: &ModeCatalog) -> &'static str {
    let canonical = MODE_ALIASES
        .iter()
        .find(|(_, list)| list.iter().any(|alias| mode_id.eq_ignore_ascii_case(alias)))
        .map(|(name, _)| *name);
    if yolo_live && canonical != Some("plan") {
        return "bypassPermissions";
    }
    let has_default = advertised_mode("default", "default", catalog).is_some();
    if !has_default && catalog.initial.as_deref() == Some(mode_id) && !is_bypass_mode(mode_id) {
        return "default";
    }
    canonical.unwrap_or("default")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog(ids: &[&str], initial: Option<&str>) -> ModeCatalog {
        ModeCatalog {
            available: ids
                .iter()
                .map(|id| ModeInfo {
                    id: (*id).into(),
                    name: (*id).into(),
                })
                .collect(),
            initial: initial.map(str::to_owned),
            current: initial.map(str::to_owned),
        }
    }

    #[test]
    fn a_tool_call_id_used_again_in_a_later_turn_is_a_new_call() {
        let mut st = TranslateState::default();
        let say = |st: &mut TranslateState, kind: &str, status: &str| {
            let update = json!({ "sessionUpdate": kind, "toolCallId": "call_0", "status": status, "rawInput": { "n": 1 } });
            let (updates, _) = translate_update(&update, st, false);
            let ids = updates.into_iter().filter_map(|update| match update {
                AgentUpdate::ToolUse { id, .. } => Some(format!("use {id}")),
                AgentUpdate::ToolResult { tool_use_id, .. } => {
                    Some(format!("result {tool_use_id}"))
                }
                _ => None,
            });
            ids.collect::<Vec<_>>()
        };
        st.begin_turn();
        assert_eq!(st.call_asking("call_0"), "call_0");
        assert_eq!(say(&mut st, "tool_call", "pending"), ["use call_0"]);
        // The same call, announced again.
        assert!(say(&mut st, "tool_call", "in_progress").is_empty());
        // It runs on into the next turn.
        st.begin_turn();
        assert!(say(&mut st, "tool_call_update", "in_progress").is_empty());
        assert_eq!(st.call_asking("call_0"), "call_0");
        assert_eq!(
            say(&mut st, "tool_call_update", "completed"),
            ["result call_0"]
        );
        st.begin_turn();
        // A late word on the one that is done.
        assert!(say(&mut st, "tool_call_update", "completed").is_empty());
        assert_eq!(st.call_asking("call_0"), "call_0#2");
        assert_eq!(say(&mut st, "tool_call", "pending"), ["use call_0#2"]);
        assert_eq!(st.call_asking("call_0"), "call_0#2");
        assert_eq!(
            say(&mut st, "tool_call_update", "failed"),
            ["result call_0#2"]
        );
        // An agent that never announces its calls.
        st.begin_turn();
        assert_eq!(
            say(&mut st, "tool_call_update", "pending"),
            ["use call_0#3"]
        );
    }

    #[test]
    fn a_call_is_shown_once_with_the_input_it_gets_after_it_was_announced() {
        let mut st = TranslateState::default();
        let say = |st: &mut TranslateState, mut update: Value| {
            update["toolCallId"] = "c".into();
            let (updates, _) = translate_update(&update, st, false);
            let calls = updates.into_iter().filter_map(|update| match update {
                AgentUpdate::ToolUse { name, input, .. } => Some((name, input)),
                _ => None,
            });
            calls.collect::<Vec<_>>()
        };
        let announced = json!({ "sessionUpdate": "tool_call", "title": "bash", "status": "pending", "rawInput": { "cwd": "/w" } });
        let runs = json!({ "sessionUpdate": "tool_call_update", "title": "List files", "status": "in_progress", "rawInput": { "command": "ls" } });
        let done = json!({ "sessionUpdate": "tool_call_update", "status": "completed", "rawInput": { "command": "ls" } });
        let shown = |input: Value| vec![("bash".to_owned(), input)];
        assert!(say(&mut st, announced.clone()).is_empty());
        assert_eq!(
            say(&mut st, runs.clone()),
            shown(json!({ "command": "ls" }))
        );
        assert!(say(&mut st, runs.clone()).is_empty());
        assert!(say(&mut st, done.clone()).is_empty());

        // The input comes only with the end.
        st.begin_turn();
        let mut empty = announced.clone();
        empty["rawInput"] = json!({});
        assert!(say(&mut st, empty).is_empty());
        assert_eq!(
            say(&mut st, done.clone()),
            shown(json!({ "command": "ls" }))
        );

        // It runs, and what it runs follows.
        st.begin_turn();
        assert!(say(&mut st, announced.clone()).is_empty());
        let mut silent = runs.clone();
        silent.as_object_mut().unwrap().remove("rawInput");
        assert_eq!(say(&mut st, silent.clone()), shown(json!({})));
        assert!(say(&mut st, silent).is_empty());
        assert_eq!(say(&mut st, runs), shown(json!({ "command": "ls" })));

        // A question that does not say what the call is does not settle it.
        st.begin_turn();
        assert!(say(&mut st, announced.clone()).is_empty());
        assert!(st.show_asking(&json!({ "toolCallId": "c" })).is_some());
        assert_eq!(say(&mut st, done), shown(json!({ "command": "ls" })));

        // The agent asks first, or the turn ends first.
        for ask in [true, false] {
            st.begin_turn();
            st.calls.clear();
            assert!(say(&mut st, announced.clone()).is_empty());
            let asked = json!({ "toolCallId": "c", "rawInput": { "command": "rm" } });
            let (update, input) = match ask {
                true => (st.show_asking(&asked), json!({ "command": "rm" })),
                false => (st.show_held().pop(), json!({})),
            };
            let expected = AgentUpdate::ToolUse {
                id: "c".into(),
                name: "bash".into(),
                input,
            };
            assert_eq!(update, Some(expected));
            assert!(st.show_held().is_empty());
        }
    }

    #[test]
    fn a_call_that_waits_for_its_input_comes_before_what_is_said_after_it() {
        let mut st = TranslateState::default();
        let mut say = |update: Value| {
            let (updates, _) = translate_update(&update, &mut st, false);
            let updates = updates.into_iter().filter_map(|update| match update {
                AgentUpdate::ToolUse { input, .. } => Some(format!("call {input}")),
                AgentUpdate::AssistantText(text) => Some(text),
                _ => None,
            });
            updates.collect::<Vec<_>>()
        };
        let call = |kind: &str, input: Value| json!({ "sessionUpdate": kind, "toolCallId": "c", "status": "pending", "rawInput": input });
        assert!(say(call("tool_call", json!({}))).is_empty());
        let text = json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "a" } });
        assert_eq!(say(text), ["call {}", "a"]);
        assert_eq!(
            say(call("tool_call_update", json!({ "path": "x" }))),
            [r#"call {"path":"x"}"#]
        );
    }

    #[test]
    fn versions_default_to_one_and_refuse_others() {
        assert_eq!(negotiate_version(&json!({})), Ok(1));
        assert_eq!(negotiate_version(&json!({"protocolVersion": 1})), Ok(1));
        let err = negotiate_version(&json!({"protocolVersion": 2})).unwrap_err();
        assert!(err.contains("version 2"), "{err}");
    }

    #[test]
    fn capabilities_read_load_resume_mcp_and_images() {
        let caps = AgentCaps::from_initialize(&json!({
            "agentCapabilities": {
                "loadSession": true,
                "mcpCapabilities": {"http": true},
                "promptCapabilities": {"image": true},
                "sessionCapabilities": {"resume": {}}
            }
        }));
        assert!(caps.load_session && caps.resume_session && caps.mcp_http && caps.images);
        assert_eq!(caps.resume_method(), Some("session/load"));
        let bare = AgentCaps::from_initialize(&json!({"protocolVersion": 1}));
        assert_eq!(bare, AgentCaps::default());
        assert_eq!(bare.resume_method(), None);
    }

    #[test]
    fn modes_map_by_alias_or_advertised_id() {
        let claude_like = catalog(
            &["default", "acceptEdits", "plan", "bypassPermissions"],
            Some("default"),
        );
        let t = resolve_mode("acceptEdits", &claude_like, "A").unwrap();
        assert_eq!(t.acp_mode.as_deref(), Some("acceptEdits"));
        let t = resolve_mode("bypassPermissions", &claude_like, "A").unwrap();
        assert_eq!(
            (t.acp_mode.as_deref(), t.yolo),
            (Some("bypassPermissions"), true)
        );
        let codex_like = catalog(&["read-only", "auto", "full-access"], Some("auto"));
        assert_eq!(
            resolve_mode("plan", &codex_like, "A")
                .unwrap()
                .acp_mode
                .as_deref(),
            Some("read-only")
        );
        assert_eq!(
            resolve_mode("yolo", &codex_like, "A")
                .unwrap()
                .acp_mode
                .as_deref(),
            Some("full-access")
        );
        assert!(resolve_mode("acceptEdits", &codex_like, "A").is_err());
        // No modes at all: bypass is Workspacer's own, Ask changes nothing.
        let none = ModeCatalog::default();
        assert_eq!(
            resolve_mode("bypassPermissions", &none, "A").unwrap(),
            ModeTarget {
                acp_mode: None,
                yolo: true,
                canonical: "bypassPermissions".into()
            }
        );
        assert_eq!(resolve_mode("default", &none, "A").unwrap().acp_mode, None);
        assert!(resolve_mode("plan", &none, "A").is_err());
        assert!(resolve_mode("sideways", &codex_like, "A").is_err());
        // Observed spelling: the starting mode is "Ask" when no alias is.
        assert_eq!(observed_mode("auto", false, &codex_like), "default");
        assert_eq!(
            observed_mode("full-access", false, &codex_like),
            "bypassPermissions"
        );
        assert_eq!(observed_mode("read-only", true, &codex_like), "plan");
        assert_eq!(
            observed_mode("acceptEdits", false, &claude_like),
            "acceptEdits"
        );
    }

    #[test]
    fn ask_returns_to_the_starting_mode_or_refuses() {
        // No Ask alias: back to where the session started.
        let started_auto = catalog(&["read-only", "auto", "full-access"], Some("auto"));
        let mut live = started_auto.clone();
        live.current = Some("full-access".into());
        assert_eq!(
            default_mode_fallback(&live, "Agent"),
            Ok(Some("auto".into()))
        );
        let t = resolve_mode("default", &live, "Agent").unwrap();
        assert_eq!(
            t,
            ModeTarget {
                acp_mode: Some("auto".into()),
                yolo: false,
                canonical: "default".into()
            }
        );
        // A starting mode that itself skips approvals has no way back.
        let started_full = catalog(&["read-only", "auto", "full-access"], Some("full-access"));
        let err = resolve_mode("default", &started_full, "Agent").unwrap_err();
        assert!(err.contains("restart the session"), "{err}");
        // Neither has an unknown starting mode.
        let unknown = catalog(&["read-only", "auto", "full-access"], None);
        assert!(default_mode_fallback(&unknown, "Agent")
            .unwrap_err()
            .contains("restart the session"));
        // An Ask alias always wins over the fallback.
        let with_ask = catalog(&["ask", "code", "yolo"], Some("yolo"));
        assert_eq!(
            resolve_mode("default", &with_ask, "A")
                .unwrap()
                .acp_mode
                .as_deref(),
            Some("ask")
        );
    }

    #[test]
    fn channels_follow_what_the_session_offered() {
        assert_eq!(
            model_channels(&json!({"configOptions": [{"id": "model"}, {"id": "thought_level"}]})),
            Channels {
                model: ModelChannel::ConfigOption,
                effort: true
            }
        );
        assert_eq!(
            model_channels(&json!({"models": {"currentModelId": "m1", "availableModels": []}})),
            Channels {
                model: ModelChannel::SetModel,
                effort: false
            }
        );
        assert_eq!(model_channels(&Value::Null), Channels::default());
        assert_eq!(
            current_model(&json!({"models": {"currentModelId": "m1"}})).as_deref(),
            Some("m1")
        );
    }

    #[test]
    fn approving_picks_the_one_time_option_or_cancels() {
        let request = |options: Value| {
            parse_permission_request(
                json!(7),
                &json!({
                    "sessionId": "s",
                    "toolCall": {"toolCallId": "t", "title": "rm -rf build"},
                    "options": options,
                }),
            )
        };
        let approve = ManagedDecision::from(true);
        let both = request(json!([
            {"optionId": "always", "name": "Always", "kind": "allow_always"},
            {"optionId": "once", "name": "Once", "kind": "allow_once"},
        ]));
        let outcome = permission_outcome(&both, &approve);
        assert_eq!(outcome, json!({"outcome": "selected", "optionId": "once"}));
        assert!(!approval_unanswerable(&approve, &outcome));

        // Only a standing grant or an unknown kind on offer: never chosen
        // for a one-time approval.
        let standing = request(json!([
            {"optionId": "always", "name": "Always", "kind": "allow_always"},
            {"optionId": "no", "name": "No", "kind": "reject_once"},
        ]));
        let outcome = permission_outcome(&standing, &approve);
        assert_eq!(outcome, cancelled_outcome());
        assert!(approval_unanswerable(&approve, &outcome));
        let odd = request(json!([{"optionId": "x", "name": "X", "kind": "something"}]));
        assert_eq!(permission_outcome(&odd, &approve), cancelled_outcome());

        // The standing grant is still there when the user picks it.
        let always = ManagedDecision {
            approve: true,
            always_option: Some(standing.always_map[0].0.clone()),
            ..Default::default()
        };
        assert_eq!(
            permission_outcome(&standing, &always),
            json!({"outcome": "selected", "optionId": "always"})
        );
        // A rejection with no reject option is cancelled too, and that is
        // not an approval that went unanswered.
        let reject = ManagedDecision::from(false);
        let outcome = permission_outcome(&odd, &reject);
        assert_eq!(outcome, cancelled_outcome());
        assert!(!approval_unanswerable(&reject, &outcome));
    }

    #[test]
    fn cumulative_usd_cost_is_handed_over_as_deltas() {
        let mut st = TranslateState::default();
        let usd = |amount: f64| json!({"sessionUpdate": "usage_update", "used": 10, "size": 100, "cost": {"amount": amount, "currency": "USD"}});
        let cost = |u: Vec<AgentUpdate>| match u.as_slice() {
            [AgentUpdate::Usage { cost_usd, .. }] => *cost_usd,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            cost(translate_update(&usd(0.5), &mut st, false).0),
            Some(0.5)
        );
        assert_eq!(
            cost(translate_update(&usd(0.75), &mut st, false).0),
            Some(0.25)
        );
        let eur =
            json!({"sessionUpdate": "usage_update", "cost": {"amount": 3.0, "currency": "EUR"}});
        assert!(translate_update(&eur, &mut st, false).0.is_empty());
    }

    #[test]
    fn a_resumed_sessions_cost_counts_on_whether_or_not_the_agent_does() {
        let reports = |totals: &[f64]| -> f64 {
            let mut st = TranslateState {
                earlier_cost_usd: Some(3.5),
                ..Default::default()
            };
            let mut new = 0.0;
            for amount in totals {
                let update = json!({"sessionUpdate": "usage_update", "cost": {"amount": amount, "currency": "USD"}});
                let update = translate_update(&update, &mut st, false).0;
                let [AgentUpdate::Usage { cost_usd, .. }] = update.as_slice() else {
                    panic!("{update:?}");
                };
                new += cost_usd.unwrap();
            }
            new
        };
        assert_eq!(reports(&[4.0, 4.5]), 1.0);
        assert_eq!(reports(&[0.5, 4.0]), 4.0);
    }

    /// The files that the updates and questions `said` tell of.
    fn files_of(st: &mut TranslateState, said: &[Value], replaying: bool) -> Vec<Changed> {
        let mut files = Vec::new();
        for update in said {
            if update.get("sessionUpdate").is_none() {
                st.show_asking(update);
                continue;
            }
            let (updates, _) = translate_update(update, st, replaying);
            for (nth, update) in updates.iter().enumerate() {
                if let AgentUpdate::Files {
                    tool_use_id,
                    files: new,
                } = update
                {
                    assert!(
                        matches!(&updates[nth - 1], AgentUpdate::ToolResult { tool_use_id: id, is_error: false, .. } if id == tool_use_id)
                    );
                    files.extend(new.iter().cloned());
                }
            }
        }
        files
    }

    fn file(path: &str, change: FileChange) -> Vec<Changed> {
        vec![Changed::new(path, change)]
    }

    fn diff(path: &str, old: Value, kind: Option<&str>) -> Value {
        let mut diff = json!({ "type": "diff", "path": path, "oldText": old, "newText": "new\n" });
        if let Some(kind) = kind {
            diff["_meta"] = json!({ "kind": kind });
        }
        diff
    }

    /// Gemini 0.74.1 `--acp`: the call, the question, the end.
    fn gemini(title: &str, path: &str, diff: Value, ends: Value) -> [Value; 3] {
        let call = json!({ "sessionUpdate": "tool_call", "toolCallId": "g", "status": "pending", "title": title, "content": [diff], "locations": [{ "path": path }], "kind": "edit" });
        let mut asks = call.clone();
        asks.as_object_mut().unwrap().remove("sessionUpdate");
        let mut ended = json!({ "sessionUpdate": "tool_call_update", "toolCallId": "g", "title": title, "locations": [{ "path": path }], "kind": "edit" });
        ended
            .as_object_mut()
            .unwrap()
            .extend(ends.as_object().unwrap().clone());
        [call, asks, ended]
    }

    #[test]
    fn the_diffs_of_a_call_say_what_it_changed() {
        use FileChange as F;
        let text =
            |text: &str| json!({ "type": "content", "content": { "type": "text", "text": text } });
        let mut st = TranslateState::default();
        let mut of = |said: &[Value]| {
            st.begin_turn();
            files_of(&mut st, said, false)
        };
        // Claude's adapter 0.16.2, which never has the old text of a whole file.
        for (said, change) in [
            ("File created successfully at: /w/a.txt", F::Added),
            (
                "The file /w/a.txt has been updated successfully.",
                F::Modified,
            ),
        ] {
            let meta = json!({ "claudeCode": { "toolName": "Write" } });
            let call = json!({ "sessionUpdate": "tool_call", "toolCallId": "c", "status": "pending", "title": "Write /w/a.txt", "kind": "edit", "content": [diff("/w/a.txt", Value::Null, None)], "locations": [{ "path": "/w/a.txt" }], "_meta": meta });
            let ended = json!({ "sessionUpdate": "tool_call_update", "toolCallId": "c", "status": "completed", "rawOutput": said, "_meta": meta });
            assert_eq!(of(&[call, ended]), file("/w/a.txt", change), "{said}");
        }
        for (path, old, kind, change) in [
            ("/w/new.txt", json!(""), "add", F::Added),
            ("/w/over.txt", json!("one\n"), "modify", F::Modified),
        ] {
            let diff = diff(path, old, Some(kind));
            let ends = json!({ "status": "completed", "content": [diff] });
            let said = gemini("Writing to it", path, diff, ends);
            assert_eq!(of(&said), file(path, change));
        }
        let edit = diff("/w/edit.txt", json!("one\n"), Some("modify"));
        let ends = json!({ "status": "completed", "content": [edit] });
        let said = gemini("edit.txt: two => TWO", "/w/edit.txt", edit.clone(), ends);
        assert_eq!(of(&said), file("/w/edit.txt", F::Modified));

        // Only the call and the question have the diff.
        let born = diff("/w/byedit.txt", Value::Null, Some("add"));
        let ends = json!({ "status": "completed", "content": [text("Created byedit.txt")] });
        let said = gemini("Create byedit.txt", "/w/byedit.txt", born, ends);
        assert_eq!(of(&said), file("/w/byedit.txt", F::Added));

        // The user refused.
        let ends = json!({ "status": "failed", "content": [text("Tool \"replace\" was canceled by the user.")] });
        let said = gemini("deny.txt: two => x", "/w/edit.txt", edit, ends);
        assert_eq!(of(&said), []);
        // It did not work.
        let said = [
            json!({ "sessionUpdate": "tool_call", "toolCallId": "g", "status": "in_progress", "title": "fail.txt: nope => x", "content": [], "locations": [{ "path": "/w/fail.txt" }], "kind": "edit" }),
            json!({ "sessionUpdate": "tool_call_update", "toolCallId": "g", "status": "failed", "content": [text("Could not find an exact match")], "kind": "edit" }),
        ];
        assert_eq!(of(&said), []);
    }

    #[test]
    fn a_replay_with_bare_names_says_no_files() {
        let mut st = TranslateState::default();
        let mut said = json!({ "sessionUpdate": "tool_call", "toolCallId": "g", "status": "completed", "title": "WriteFile", "content": [diff("x.txt", json!(""), None)], "kind": "edit" });
        assert_eq!(files_of(&mut st, &[said.clone()], true), []);
        said["toolCallId"] = "h".into();
        said["content"][0]["path"] = "/w/d/x.txt".into();
        assert_eq!(
            files_of(&mut st, &[said], true),
            file("/w/d/x.txt", FileChange::Unknown)
        );
    }

    /// OpenCode 1.19.6 `acp`: the call, its input, the end.
    fn opencode(name: &str, path: Option<&str>, input: Value, ends: Value) -> [Value; 3] {
        let locations = path.map(|path| json!({ "path": path }));
        let locations: Vec<_> = locations.into_iter().collect();
        [
            json!({ "sessionUpdate": "tool_call", "toolCallId": "o", "title": name, "kind": "edit", "status": "pending", "locations": [], "rawInput": {} }),
            json!({ "sessionUpdate": "tool_call_update", "toolCallId": "o", "status": "in_progress", "kind": "edit", "title": name, "locations": locations, "rawInput": input }),
            json!({ "sessionUpdate": "tool_call_update", "toolCallId": "o", "status": "completed", "title": "new.txt", "content": [], "rawOutput": ends }),
        ]
    }

    /// As `session/load` tells it: the title is no longer the tool's name.
    fn replayed([mut call, input, ended]: [Value; 3]) -> [Value; 2] {
        call["title"] = ended["title"].clone();
        call["locations"] = input["locations"].clone();
        call["rawInput"] = input["rawInput"].clone();
        [call, ended]
    }

    #[test]
    fn what_name_and_input_tell_is_not_told_twice() {
        use FileChange as F;
        let path = "/w/new.txt";
        let wrote = |exists: bool| json!({ "output": "Wrote file successfully.", "metadata": { "filepath": path, "exists": exists } });
        let input = json!({ "filePath": path, "content": "hello\n" });
        let patch = "*** Begin Patch\n*** Update File: a\n*** Move to: b\n*** Delete File: c\n*** End Patch\n";
        let patched = json!({ "output": "Success. Updated the following files:\nM b\nD c", "metadata": { "files": [
            { "filePath": "/w/a", "relativePath": "b", "type": "move", "movePath": "/w/b" },
            { "filePath": "/w/c", "relativePath": "c", "type": "delete" },
        ] } });
        let moved = Changed {
            old_path: Some("/w/a".into()),
            ..Changed::new("/w/b", F::Renamed)
        };
        let mut edit = opencode(
            "edit",
            Some(path),
            json!({ "filePath": path, "oldString": "two", "newString": "TWO" }),
            json!({ "output": "Edit applied successfully.", "metadata": {} }),
        );
        edit[2]["content"] = json!([diff(path, json!("two"), None)]);
        let cases = [
            (
                opencode("write", Some(path), input.clone(), wrote(false)),
                file(path, F::Added),
            ),
            (
                opencode("write", Some(path), input, wrote(true)),
                file(path, F::Modified),
            ),
            (edit, file(path, F::Modified)),
            (
                opencode("apply_patch", None, json!({ "patchText": patch }), patched),
                vec![moved, Changed::new("/w/c", F::Deleted)],
            ),
        ];
        let mut st = TranslateState::default();
        for (said, expected) in cases {
            st.begin_turn();
            assert_eq!(files_of(&mut st, &said, false), []);
            st.begin_turn();
            assert_eq!(files_of(&mut st, &replayed(said), true), expected);
        }
    }

    #[test]
    fn the_kind_of_a_call_says_what_its_locations_are() {
        use FileChange as F;
        let mut st = TranslateState::default();
        for (kind, change) in [
            ("delete", Some(F::Deleted)),
            ("edit", Some(F::Unknown)),
            ("move", Some(F::Unknown)),
            ("read", None),
            ("execute", None),
        ] {
            // The id is used again each turn.
            st.begin_turn();
            let call = json!({ "sessionUpdate": "tool_call", "toolCallId": "c", "status": "pending", "title": "Do it", "kind": kind, "locations": [{ "path": "/w/a" }, { "path": "/w/b" }, { "path": "/w/a" }] });
            let ended = json!({ "sessionUpdate": "tool_call_update", "toolCallId": "c", "status": "completed" });
            let expected = change.map(|change| ["/w/a", "/w/b"].map(|at| Changed::new(at, change)));
            let expected: Vec<_> = expected.into_iter().flatten().collect();
            assert_eq!(files_of(&mut st, &[call, ended.clone()], false), expected);
            assert!(st.calls["c"].files.is_none());
            assert_eq!(files_of(&mut st, &[ended], false), []);
        }
        // What an earlier call under the id said is not of a later one.
        st.begin_turn();
        let call = json!({ "sessionUpdate": "tool_call", "toolCallId": "c", "status": "completed", "title": "Do it", "kind": "edit" });
        assert_eq!(files_of(&mut st, &[call], false), []);
        // A call that never ended is forgotten.
        st.begin_turn();
        let call = json!({ "sessionUpdate": "tool_call", "toolCallId": "d", "status": "in_progress", "title": "Do it", "kind": "edit", "locations": [{ "path": "/w/a" }] });
        assert_eq!(files_of(&mut st, &[call], false), []);
        st.begin_turn();
        assert!(st.calls["d"].files.is_some());
        st.begin_turn();
        assert!(st.calls["d"].files.is_none());
    }

    #[test]
    fn each_file_is_in_the_chat_once_right_behind_the_result() {
        use crate::session::conversation::ConversationItem as I;
        let store = crate::session::SessionStore::new();
        let conv = crate::session::ConversationStore::default();
        store.register_managed("s", "/w", "acp");
        let mut st = TranslateState::default();
        let mut mode = crate::session::SessionMode::Responding;
        let mut acc = crate::providers::UsageAcc::default();
        let diff = diff("/w/a", json!(""), Some("add"));
        let ends = json!({ "status": "completed", "content": [diff, diff] });
        let by_diff = gemini("Writing to a", "/w/a", diff, ends);
        let wrote =
            json!({ "output": "Wrote file successfully.", "metadata": { "exists": false } });
        let input = json!({ "filePath": "/w/b", "content": "x" });
        let by_input = opencode("write", Some("/w/b"), input, wrote);
        for said in by_diff.iter().chain(&by_input) {
            let updates = match said.get("sessionUpdate") {
                Some(_) => translate_update(said, &mut st, false).0,
                None => st.show_asking(said).into_iter().collect(),
            };
            crate::providers::apply_updates(&store, &conv, "s", updates, &mut mode, &mut acc);
        }
        let items = conv.snapshot("s").unwrap().1;
        let told = items.iter().map(|item| match item {
            I::ToolUse { id, .. } => format!("call {id}"),
            I::ToolResult { tool_use_id, .. } => format!("result {tool_use_id}"),
            I::File {
                path,
                change,
                linked,
                ..
            } => {
                assert!(linked.timestamp.is_some());
                format!("{path} {change:?} {:?}", linked.by.tool_use_id)
            }
            other => panic!("{other:?}"),
        });
        assert_eq!(
            told.collect::<Vec<_>>(),
            [
                "call g",
                "result g",
                r#"/w/a Added Some("g")"#,
                "call o",
                "result o",
                r#"/w/b Unknown Some("o")"#
            ]
        );
    }
}
