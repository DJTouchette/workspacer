//! The tool calls of a rollout, in the form the app-server tells them live.
//!
//! Since 0.155 a rollout has the app-server's own items, which say how each
//! call went. Beside them, and alone in an older one, is what the model asked
//! for and was answered: other names for the same tools, outputs with a header,
//! and a command that goes on for longer in the outputs of several calls.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{json, Value};

use super::super::{file::record_id, ConversationItem};
use crate::providers::codex::{command_as_written, translate_item};
use crate::providers::AgentUpdate;

/// Which calls a file tells of, and which of their results, each by its
/// [`call_key`].
#[derive(Debug, Clone, Default)]
pub struct Told {
    pub begun: HashSet<u64>,
    pub over: HashSet<u64>,
    /// The message or thought at the end of the chat that the file does not have
    /// yet.
    pub writing: Option<String>,
}

impl Told {
    pub fn add(&mut self, other: &Told) {
        self.begun.extend(&other.begun);
        self.over.extend(&other.over);
    }

    /// The user said `text` in `turn`, as what nobody knows.
    pub(super) fn sent(&mut self, turn: &str, text: &str) {
        self.begun.insert(call_key(turn, text.trim()));
    }

    /// Whether the chat has this message from the file, under another id.
    pub fn is_sent(&self, turn: &str, text: &str) -> bool {
        self.begun.contains(&call_key(turn, text.trim()))
    }

    /// The conversation was compacted in `turn`, which the item `id` says if
    /// the file has those.
    pub(super) fn compacted(&mut self, turn: &str, id: Option<&str>) {
        let any = id.map_or("compacted", |_| "");
        let id = id.map(|id| call_key(turn, id));
        self.over
            .extend(id.into_iter().chain([call_key(turn, any)]));
    }

    /// Whether the chat has the compaction that a driver is told of in `turn`,
    /// by the item `id` or as an older Codex does: a newer one says the same in
    /// both ways.
    pub fn is_compacted(&self, turn: &str, id: Option<&str>) -> bool {
        let keys = [
            call_key(turn, "compacted"),
            call_key(turn, id.unwrap_or("")),
        ];
        keys.iter().any(|key| self.over.contains(key))
    }

    /// A driver took that in.
    pub fn heard_compacted(&mut self, turn: &str) {
        self.over.insert(call_key(turn, ""));
    }
}

/// The name of the call `id` of `turn`: a model may use the id again in the
/// next one.
pub fn call_key(turn: &str, id: &str) -> u64 {
    record_id(&format!("{turn} {id}"))
}

/// What is known of the calls so far.
#[derive(Clone, Default)]
pub(super) struct Tools {
    /// The file has the app-server's items.
    pub(super) has_items: bool,
    pub(super) told: Told,
    /// Calls that are not shown, whose outputs come later.
    unshown: HashSet<String>,
    /// Shown calls without a result yet.
    open: HashSet<u64>,
    done: HashMap<u64, Done>,
    /// The ones of those that are not over.
    halves: Vec<u64>,
    /// Calls to Codex's own tools for subagents: which, and for which agents.
    agents: HashMap<String, (&'static str, Vec<String>)>,
    /// Commands that go on after their call was answered, by Codex's number
    /// for them: the call, and what they said so far.
    running: BTreeMap<u64, Running>,
    /// The calls that ask one of those for more.
    polls: HashMap<String, u64>,
}

#[derive(Clone)]
struct Running {
    call: String,
    key: u64,
    said: String,
}

/// A call with a result, on the line that ends there. Until its turn ends the
/// other half of it can come: what the model was answered, or the app-server's
/// item.
#[derive(Clone)]
enum Done {
    Output(u64, String),
    /// With what a command said, as the item has it.
    Item(u64, Option<String>),
    Over,
}

/// Where what a call says comes from.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Answer {
    /// It is not shown, or was.
    Nothing,
    Output,
    /// It takes more than the output to tell: this is the app-server's item.
    Item(Value),
    /// The item on the line that ends there lacks some of this.
    More(u64, String),
}

/// Whether `all` is what `part` says, with more before it. Before 0.160 the item
/// of a command that paused has only what it said after that, and the one of a
/// command that was refused has nothing.
pub(in super::super) fn has_more(all: &str, part: &str) -> bool {
    let (all, part) = (all.trim_end(), part.trim_end());
    all.len() > part.len() && all.ends_with(part)
}

/// What the app-server's item of a call comes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ItemSays {
    /// The call, which is not shown yet, and its result.
    All,
    Result,
    /// Its result, instead of the output on the line that ends here.
    Instead(u64),
    /// Nothing: a command that was interrupted has its result by then, and ends
    /// later all the same.
    Nothing,
}

impl Tools {
    /// Take in a call of `turn`. `false` for one that is not shown.
    pub(super) fn call(
        &mut self,
        (turn, id): (&str, &str),
        name: &str,
        namespace: &str,
        arguments: &str,
    ) -> bool {
        let input = || parsed(arguments).unwrap_or_default();
        let shown = match name {
            _ if TOLD_OTHERWISE.contains(&name) => false,
            "write_stdin" => {
                let command = input()["session_id"].as_u64();
                let command = command.filter(|command| self.running.contains_key(command));
                self.polls
                    .extend(command.map(|command| (id.to_owned(), command)));
                command.is_none() && !self.has_items
            }
            // A script, whose input is not JSON, and the call that waits for the
            // rest of one. What it ran has items.
            "exec" if self.has_items => parsed(arguments).is_some(),
            "wait" if self.has_items => input().get("cell_id").is_none(),
            // Codex applies the patch itself, and the item is one of a patch.
            "exec_command" if self.has_items => !applies_a_patch(&input()["cmd"]),
            _ => true,
        };
        if !shown {
            self.unshown.insert(id.to_owned());
            return false;
        }
        let key = call_key(turn, id);
        self.told.begun.insert(key);
        self.done.remove(&key);
        self.open.insert(key);
        if self.has_items {
            return true;
        }
        if let Some(tool) = agents_tool(name, namespace) {
            self.agents
                .insert(id.to_owned(), (tool, agents_of(&input())));
        }
        shown
    }

    /// Take in the item of a call of `turn` on the line that ends at `end`, and
    /// what it has of what a command said. That again if all of it is known.
    pub(super) fn item(
        &mut self,
        (turn, id): (&str, &str),
        said: Option<String>,
        end: u64,
    ) -> (ItemSays, Option<String>) {
        let key = call_key(turn, id);
        let was_open = self.open.remove(&key);
        self.told.begun.insert(key);
        self.told.over.insert(key);
        let running = self.running.values().find(|ran| ran.key == key);
        let mut all = running.map(|ran| ran.said.clone());
        let says = match self.done.remove(&key) {
            Some(Done::Output(line, output)) => {
                all = Some(output);
                ItemSays::Instead(line)
            }
            Some(_) => ItemSays::Nothing,
            None if was_open => ItemSays::Result,
            None => ItemSays::All,
        };
        let has_more = |all: &String| said.as_ref().is_some_and(|said| has_more(all, said));
        let all = all.filter(has_more);
        self.done.insert(key, Done::Item(end, said));
        self.halves.push(key);
        (says, all)
    }

    /// Whether the call is one of this file, or of one it builds on.
    pub(super) fn knows(&self, turn: &str, id: &str) -> bool {
        self.told.begun.contains(&call_key(turn, id))
    }

    /// Whether it took in the call `id` of `turn`, shown or not.
    pub(super) fn has_called(&self, turn: &str, id: &str) -> bool {
        self.unshown.contains(id) || self.knows(turn, id)
    }

    fn answer(&mut self, key: u64, done: Done) {
        self.open.remove(&key);
        self.told.over.insert(key);
        self.done.insert(key, done);
        self.halves.push(key);
    }

    /// All that a command said, if its item lacks some of it.
    fn rest_of(&self, key: u64, all: &str) -> Answer {
        match self.done.get(&key) {
            Some(Done::Item(line, Some(said))) if has_more(all, said) => {
                Answer::More(*line, all.to_owned())
            }
            _ => Answer::Nothing,
        }
    }

    /// Take in the output, a JSON value on the line ending at `end`, of a call
    /// of `turn`.
    pub(super) fn output(&mut self, (turn, id): (&str, &str), output: &str, end: u64) -> Answer {
        let text = || serde_json::from_str::<String>(output).unwrap_or_default();
        let goes_on = || {
            let goes_on = memchr::memmem::find(output.as_bytes(), RUNNING.as_bytes()).is_some();
            goes_on.then(text).filter(|text| {
                let said = ran(text);
                said.is_some_and(|said| said.goes_on.is_some())
            })
        };
        if self.unshown.remove(id) {
            let polled = self.polls.remove(id);
            return polled.map_or(Answer::Nothing, |command| self.more(command, &text()));
        }
        let key = call_key(turn, id);
        if self.has_items && self.done.contains_key(&key) {
            return self.rest_of(key, &said_in(output));
        }
        if let Some((tool, agents)) = self.agents.remove(id) {
            self.answer(key, Done::Over);
            return answered(id, tool, &agents, &text()).map_or(Answer::Output, Answer::Item);
        }
        let is_open = !self.has_items || self.open.contains(&key);
        let goes_on = goes_on().filter(|_| is_open);
        let Some((text, command)) = goes_on.and_then(|text| {
            let said = ran(&text)?;
            Some((said.text.to_owned(), said.goes_on?))
        }) else {
            // It did not come to run, was interrupted, or its item is late.
            let done = match self.has_items {
                true => Done::Output(end, said_in(output)),
                false => Done::Over,
            };
            self.answer(key, done);
            return Answer::Output;
        };
        let (call, said) = (id.to_owned(), text);
        self.running.insert(command, Running { call, key, said });
        Answer::Nothing
    }

    /// What the commands said that go on as the turn ends. What they say later
    /// is shown where it is asked for.
    pub(super) fn turn_ended(&mut self) -> Vec<Value> {
        for key in std::mem::take(&mut self.halves) {
            self.done.entry(key).and_modify(|done| *done = Done::Over);
        }
        let mut left: Vec<_> = std::mem::take(&mut self.running).into_values().collect();
        // Their items come once they end.
        left.retain(|_| !self.has_items);
        left.iter().for_each(|ran| self.answer(ran.key, Done::Over));
        let left = left.into_iter();
        left.map(
            |ran| json!({"type": "commandExecution", "id": ran.call, "aggregatedOutput": ran.said}),
        )
        .collect()
    }

    /// Take in what a running command said since: its item, once it has ended.
    fn more(&mut self, command: u64, output: &str) -> Answer {
        let Some((said, running)) = ran(output).zip(self.running.get_mut(&command)) else {
            return Answer::Nothing;
        };
        running.said.push_str(said.text);
        let Some(code) = said.code else {
            return Answer::Nothing;
        };
        let ran = self.running.remove(&command).expect("just found");
        if self.has_items {
            return self.rest_of(ran.key, &ran.said);
        }
        self.answer(ran.key, Done::Over);
        Answer::Item(
            json!({"type": "commandExecution", "id": ran.call, "aggregatedOutput": ran.said,
            "exitCode": code}),
        )
    }
}

/// Whether Codex takes `command` for a patch rather than run it.
fn applies_a_patch(command: &Value) -> bool {
    let command = command.as_str().unwrap_or_default().trim_start();
    let command = match command.strip_prefix("cd ") {
        Some(rest) => rest
            .split_once("&&")
            .map_or("", |(_, rest)| rest.trim_start()),
        None => command,
    };
    let starts = |name: &&str| command.starts_with(*name) && command.contains("<<");
    ["apply_patch", "applypatch"].iter().any(starts)
}

/// An item of the rollout as the app-server sends it: that spells the names
/// of its fields and what some of them say in another way.
pub(super) fn as_sent(item: &Value) -> Option<Value> {
    let mut sent = json!({});
    for (key, value) in item.as_object()? {
        sent[in_camel_case(key)] = value.clone();
    }
    let kind = item["type"].as_str()?;
    sent["type"] = json!(kind.get(..1)?.to_lowercase() + kind.get(1..)?);
    match kind {
        "CommandExecution" | "McpToolCall" | "WebSearch" => {}
        "ImageView" => {
            let path = item["path"].as_str()?;
            sent["path"] = json!(path.strip_prefix("file://").unwrap_or(path));
        }
        "FileChange" => {
            let changes = item["changes"].as_object()?.iter();
            let changes = changes.map(|(path, change)| {
                let text = |key: &str| change[key].as_str();
                let mut diff = text("unified_diff")
                    .or(text("content"))
                    .unwrap_or_default()
                    .to_owned();
                let mut kind = json!({"type": change["type"]});
                if let Some(moved) = change.get("move_path") {
                    kind["move_path"] = moved.clone();
                }
                if let Some(moved) = text("move_path") {
                    diff.push_str(&format!("\n\nMoved to: {moved}"));
                }
                json!({"path": path, "kind": kind, "diff": diff})
            });
            sent["changes"] = changes.collect();
        }
        "CollabAgentToolCall" => {
            sent["tool"] = json!(in_camel_case(item["tool"].as_str()?));
            let states = item["agents_states"].as_object().into_iter().flatten();
            let states = states.map(|(agent, status)| (agent.clone(), state(status)));
            sent["agentsStates"] = Value::Object(states.collect());
        }
        _ => return None,
    }
    Some(sent)
}

/// What a subagent is at: `"running"`, or `{"completed": "its last words"}`.
fn state(status: &Value) -> Value {
    match status.as_object().and_then(|map| map.iter().next()) {
        Some((status, message)) => json!({"status": in_camel_case(status), "message": message}),
        None => json!({"status": in_camel_case(status.as_str().unwrap_or_default())}),
    }
}

fn parsed(json: &str) -> Option<Value> {
    serde_json::from_str(json).ok()
}

/// The app-server's name for one of Codex's own tools for subagents.
fn agents_tool(name: &str, namespace: &str) -> Option<&'static str> {
    if !namespace.is_empty() && !namespace.starts_with("multi_agent") {
        return None;
    }
    Some(match name {
        "spawn_agent" => "spawnAgent",
        "send_input" => "sendInput",
        "resume_agent" => "resumeAgent",
        "wait" | "wait_agent" => "wait",
        "close_agent" => "closeAgent",
        _ => return None,
    })
}

fn agents_of(input: &Value) -> Vec<String> {
    let several = ["targets", "ids"].iter().map(|key| &input[key]);
    let several = several.filter_map(Value::as_array).flatten();
    let one = ["target", "id"].iter().map(|key| &input[key]);
    let agents = several.chain(one).filter_map(Value::as_str);
    agents.map(str::to_owned).collect()
}

/// What Codex answered a call of its tools for subagents, as an item.
fn answered(id: &str, tool: &str, agents: &[String], output: &str) -> Option<Value> {
    let output = parsed(output)?;
    let mut states = serde_json::Map::new();
    if let Some(agent) = output["agent_id"].as_str() {
        states.insert(agent.to_owned(), json!({"status": "pendingInit"}));
    }
    for (agent, status) in output["status"].as_object().into_iter().flatten() {
        states.insert(agent.clone(), state(status));
    }
    if let (Some(status), Some(agent)) = (output.get("previous_status"), agents.first()) {
        states.insert(agent.clone(), state(status));
    }
    Some(
        json!({"type": "collabAgentToolCall", "id": id, "tool": tool, "status": "completed",
        "agentsStates": states}),
    )
}

fn in_camel_case(words: &str) -> String {
    let mut parts = words.split('_');
    let mut name = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        name.extend(part.get(..1).map(str::to_uppercase));
        name.push_str(part.get(1..).unwrap_or_default());
    }
    name
}

pub(super) const STARTED: &str = "item/started";
pub(super) const ENDED: &str = "item/completed";

/// The items that are tool calls.
pub(super) const TOOLS: [&str; 6] = [
    "CommandExecution",
    "FileChange",
    "McpToolCall",
    "WebSearch",
    "ImageView",
    "CollabAgentToolCall",
];

/// Tools that are no calls in the chat: the plan it shows, and messages, which
/// the events tell.
const TOLD_OTHERWISE: [&str; 3] = [
    "update_plan",
    "send_message_to_user_async",
    "request_user_input_async",
];

const RUNNING: &str = "Process running with session ID ";

/// An output without the header Codex puts before it.
struct Ran<'a> {
    text: &'a str,
    code: Option<i64>,
    /// Codex's number for the command, if it has not ended.
    goes_on: Option<u64>,
}

fn ran(output: &str) -> Option<Ran<'_>> {
    let (mut code, mut goes_on, mut is_header) = (None, None, false);
    let mut rest = output;
    loop {
        let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
        if line == "Output:" && is_header {
            return Some(Ran {
                text: after,
                code,
                goes_on,
            });
        }
        let value = |name: &str| line.strip_prefix(name);
        if value("Wall time").is_some() {
            is_header = true;
        } else if let Some(said) = value("Process exited with code ").or(value("Exit code: ")) {
            code = Some(said.trim().parse().ok()?);
        } else if value("Script failed").is_some() {
            code = Some(1);
        } else if let Some(said) = value(RUNNING) {
            goes_on = Some(said.trim().parse().ok()?);
        } else {
            [
                "Chunk ID: ",
                "Original token count: ",
                "Script completed",
                "Script running with cell ID ",
            ]
            .iter()
            .find_map(|name| value(name))?;
        }
        rest = after;
    }
}

/// What an output, a JSON value, says itself.
fn said_in(output: &str) -> String {
    let output: Value = serde_json::from_str(output).unwrap_or_default();
    match output.as_str().and_then(ran) {
        Some(said) => said.text.to_owned(),
        None => output_text(&output).0,
    }
}

/// What the app-server's `item` shows at `method`.
pub(super) fn shown(
    method: &str,
    item: &Value,
    timestamp: Option<String>,
) -> Vec<ConversationItem> {
    let mut updates = Vec::new();
    translate_item(method, item, &mut updates);
    let items = updates.into_iter().filter_map(|update| match update {
        AgentUpdate::ToolUse { id, name, input } => Some(ConversationItem::ToolUse {
            id,
            name,
            input,
            timestamp: timestamp.clone(),
        }),
        AgentUpdate::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => Some(ConversationItem::ToolResult {
            tool_use_id,
            content,
            is_error,
            timestamp: timestamp.clone(),
        }),
        _ => None,
    });
    items.collect()
}

/// A tool's call or its output, by itself.
pub(super) fn tool(payload: &Value, timestamp: Option<String>) -> Option<ConversationItem> {
    let text = |key: &str| payload[key].as_str().unwrap_or_default();
    let id = text("call_id").to_owned();
    if text("type").ends_with("_output") {
        let (content, is_error) = output_text(&payload["output"]);
        return Some(ConversationItem::ToolResult {
            tool_use_id: id,
            content,
            is_error,
            timestamp,
        });
    }
    let name = payload["name"].as_str().unwrap_or("tool");
    let input = if text("type") == "custom_tool_call" {
        // The raw "*** Begin Patch …" of `apply_patch`, which is no JSON.
        match name {
            "apply_patch" => patch_input(text("input")),
            _ => json!({ "input": text("input") }),
        }
    } else {
        // `arguments` is JSON in a string.
        let input = &payload["arguments"];
        let input = input.as_str().and_then(parsed).unwrap_or(input.clone());
        if let Some(tool) = agents_tool(name, text("namespace")) {
            let mut item = json!({"type": "collabAgentToolCall", "id": id, "tool": tool,
                "receiverThreadIds": agents_of(&input)});
            item["prompt"] = input["message"].clone();
            item["model"] = input["model"].clone();
            return shown(STARTED, &item, timestamp).pop();
        }
        if let Some(command) = command(name, &input) {
            let item = json!({"type": "commandExecution", "id": id, "command": command});
            return shown(STARTED, &item, timestamp).pop();
        }
        let patch = ["input", "patch"]
            .iter()
            .find_map(|key| input[key].as_str());
        match patch.or(input.as_str()) {
            Some(patch) if name == "apply_patch" => patch_input(patch),
            _ => input,
        }
    };
    // Older versions name a tool of an MCP server with its server.
    let of_server = name
        .strip_prefix("mcp__")
        .and_then(|name| name.split_once("__"));
    Some(ConversationItem::ToolUse {
        id,
        name: of_server.map_or(name, |(_, name)| name).to_owned(),
        input,
        timestamp,
    })
}

/// The command of a call that runs one.
fn command(name: &str, input: &Value) -> Option<String> {
    let command = match name {
        "exec_command" => &input["cmd"],
        "shell" | "shell_command" | "container.exec" | "local_shell" => &input["command"],
        _ => return None,
    };
    match command {
        Value::String(command) => Some(command.clone()),
        parts => command_as_written(parts),
    }
}

/// The input of an `apply_patch` call from its patch: the files it touches as
/// `path` (and `paths`), and all of it as `diff`, as the app-server has them.
fn patch_input(patch: &str) -> Value {
    let paths: Vec<&str> = patch
        .lines()
        .filter_map(|line| {
            ["*** Update File: ", "*** Add File: ", "*** Delete File: "]
                .iter()
                .find_map(|start| line.strip_prefix(start))
        })
        .map(str::trim)
        .collect();
    let mut input = json!({ "diff": patch });
    if let Some(first) = paths.first() {
        input["path"] = json!(first);
    }
    if paths.len() > 1 {
        input["paths"] = json!(paths);
    }
    input
}

/// Whether Codex could not run the command, or was not allowed to.
fn did_not_run(said: &str) -> bool {
    let why = said.strip_prefix("exec_command failed");
    why.is_some_and(|why| why.starts_with(": ") || why.starts_with(" for `"))
}

/// A tool's output as text, and whether it says that the tool failed: a
/// string, an object with `content`/`output`/`text` and a success flag, or
/// that object in a string.
fn output_text(output: &Value) -> (String, bool) {
    let of_object = |map: &serde_json::Map<String, Value>| {
        let succeeded = map.get("success").and_then(Value::as_bool);
        let code = || map.get("metadata")?.get("exit_code")?.as_i64();
        let failed = succeeded.map(|ok| !ok).or_else(|| Some(code()? != 0));
        let text = ["content", "output", "text"]
            .iter()
            .find_map(|key| map.get(*key)?.as_str());
        let text = text.map_or_else(|| Value::Object(map.clone()).to_string(), str::to_owned);
        let text = match code() {
            Some(code) if text.is_empty() => format!("exit code {code}"),
            _ => text,
        };
        (text, failed.unwrap_or(false))
    };
    match output {
        Value::String(text) => {
            // Only exactly `{"output": "…", "metadata": {…}}` is Codex's own
            // wrapping. Any other JSON is what the tool answered, and is shown
            // as it is.
            match serde_json::from_str(text) {
                Ok(Value::Object(map))
                    if map.get("output").is_some_and(Value::is_string)
                        && map.get("metadata").is_some_and(Value::is_object) =>
                {
                    of_object(&map)
                }
                _ => match ran(text) {
                    Some(Ran {
                        code: Some(code),
                        text,
                        ..
                    }) => {
                        let text = match text {
                            "" => format!("exit code {code}"),
                            text => text.to_owned(),
                        };
                        (text, code != 0)
                    }
                    Some(said) => (said.text.to_owned(), false),
                    None => (text.clone(), did_not_run(text)),
                },
            }
        }
        Value::Object(map) => of_object(map),
        // What an MCP server or a script answered, or a picture, which has no
        // text.
        Value::Array(parts) => {
            let texts = parts.iter().filter_map(|part| part["text"].as_str());
            let mut texts = texts.peekable();
            let header = texts.next_if(|text| ran(text).is_some_and(|said| said.text.is_empty()));
            let failed = header.and_then(ran).is_some_and(|said| said.code.is_some());
            (texts.collect::<Vec<_>>().join("\n"), failed)
        }
        Value::Null => (String::new(), false),
        other => (other.to_string(), false),
    }
}
