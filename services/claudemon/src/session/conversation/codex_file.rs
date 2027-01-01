//! Codex's rollout as a chat's file (see [`super::file`]).
//!
//! A rollout is written in the order things happened, and says most things
//! twice: as an event (`event_msg`) and as what the model was sent or gave
//! back (`response_item`). Only the events tell what was said in the chat from
//! what Codex told the model (the folder, a summary, a subagent's end), so a
//! message is one an event names. Everything else is read from the
//! `response_item`, which has the same ids in every version.
//!
//! The ids, by the version that wrote the file:
//!
//! - A tool's call and its output have the wire's id (`call_id`).
//! - A reply and its reasoning have the wire's since 0.142 (`msg_…`, `rs_…`).
//! - A message of the user has the id we send with it since 0.142
//!   (`client_id`), or else, since 0.155, one of Codex's own.
//! - A proposed plan and an async message have the wire's.
//! - What has none is named by its turn and its number there. A file that a
//!   fork copied keeps the turns, and so these names.
//!
//! Going back: an older Codex writes how many turns were dropped
//! (`thread_rolled_back`). Since 0.155 the thread goes on in a new file, which
//! names the part of the earlier one it builds on (`history_base`), or nothing
//! if it went back to its start. A fork does the same.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{json, Value};

use super::file::{for_each_line, record_id, FileReader, Record, TakenBack};
use super::ConversationItem;
use crate::providers::codex::{async_questions, proposed_plan};
use crate::providers::codex_rollout::rollout_by_id;

/// The record that ends `turn`, by which the last one a driver heard and the
/// last one a fork keeps are found in a file.
pub fn turn_end(turn: &str) -> String {
    format!("end:{turn}")
}

#[derive(Deserialize)]
struct Line<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    payload: Option<&'a RawValue>,
}

/// What of a payload says where it belongs.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Payload<'a> {
    #[serde(rename = "type", borrow)]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow)]
    role: Option<Cow<'a, str>>,
    #[serde(borrow)]
    id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    client_id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    turn_id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    name: Option<Cow<'a, str>>,
    #[serde(borrow)]
    call_id: Option<Cow<'a, str>>,
    num_turns: Option<usize>,
    #[serde(borrow)]
    message: Option<Cow<'a, str>>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
    #[serde(borrow)]
    item: Option<&'a RawValue>,
    history_base: Option<Base>,
}

/// The part of another rollout that one builds on.
#[derive(Deserialize, Clone)]
struct Base {
    thread_id: String,
    end_byte_offset: u64,
}

/// Tools that are no calls in the chat: the plan it shows, and messages, which
/// the events tell.
const TOLD_OTHERWISE: [&str; 3] = [
    "update_plan",
    "send_message_to_user_async",
    "request_user_input_async",
];

/// Where the file is in a review. An older Codex writes what was asked twice,
/// and the answer as an event only after it was written as a message.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Review {
    #[default]
    No,
    Entered,
    Asked,
    Answered,
}

/// What a line has for the chat.
enum Says {
    /// A message or a thought, with its id, and whether a driver would have
    /// heard it under another ([`Record::unnamed`]).
    Words(String, bool),
    /// A reply around a proposed plan, which is told by itself; the same.
    Around(String, bool),
    Tool,
    Compacted,
    Began(Option<Base>),
}

/// What a line comes to.
#[derive(Default)]
struct Step {
    id: Option<u64>,
    says: Option<Says>,
    back: Option<TakenBack>,
}

impl From<Says> for Step {
    fn from(says: Says) -> Self {
        Self {
            says: Some(says),
            ..Self::default()
        }
    }
}

/// A message of the user's.
struct Sent {
    turn: String,
    /// Where the first line of its turn ends.
    from: u64,
    back: TakenBack,
}

/// A rollout that another one builds on, and how much of it it keeps.
struct Part {
    path: PathBuf,
    file: CodexFile,
    kept: u64,
    /// The thread went back to before the rest.
    went_back: bool,
}

#[derive(Default)]
pub struct CodexFile {
    /// Leave out what it builds on: a subagent's chat does not begin with its
    /// parent's.
    alone: bool,
    thread: String,
    turn: String,
    /// Where the line ends that began it.
    turn_from: u64,
    /// The file says when turns begin. In an old one that does not, each
    /// message of the user's begins one.
    says_turns: bool,
    /// How many of those there were, dropped ones too: they are its names.
    counted: usize,
    /// How many things without an id the turn has.
    unnamed: usize,
    /// Calls that are not shown, whose outputs come later.
    unshown: HashSet<String>,
    review: Review,
    /// Replies an event told of, whose `response_item` comes next.
    replies: VecDeque<String>,
    sent: Vec<Sent>,
    /// The turns, and where each one's first line ends.
    turns: Vec<(String, u64)>,
    /// Turns dropped again, from the end of their first line up to that of
    /// the record that dropped them.
    gone: Vec<(u64, u64)>,
    /// What the lines looked over come to, by where they end.
    steps: HashMap<u64, Step>,
    /// Up to where the file was looked over.
    seen: u64,
    looked_over: bool,
    /// It has events. One without shows the messages the model has.
    has_events: bool,
    untold: Vec<(u64, Says)>,
}

impl CodexFile {
    pub fn new(child: bool) -> Self {
        Self {
            alone: child,
            ..Self::default()
        }
    }

    /// Take in the next line of the file.
    fn step(&mut self, line: &[u8], end: u64) -> Step {
        let Some((row, payload)) = parse(line) else {
            return Step::default();
        };
        let kind = payload.kind.as_deref().unwrap_or_default();
        match (row.kind.as_deref().unwrap_or_default(), kind) {
            // A copied history has its original's too.
            ("session_meta", _) if self.thread.is_empty() => {
                self.thread = payload.id.as_deref().unwrap_or_default().to_owned();
                if self.alone {
                    return Step::default();
                }
                Says::Began(payload.history_base).into()
            }
            ("compacted", _) => Says::Compacted.into(),
            ("event_msg", _) => {
                if !std::mem::replace(&mut self.has_events, true) {
                    // The events name them from the start.
                    self.untold.clear();
                    self.sent.clear();
                    self.counted = 0;
                }
                self.event(&row, payload, end)
            }
            ("response_item", "message") => self.message(&row, payload, end),
            ("response_item", "reasoning") => self.words(payload.id).into(),
            ("response_item", "function_call" | "custom_tool_call") => {
                let name = payload.name.as_deref().unwrap_or_default();
                if TOLD_OTHERWISE.contains(&name) {
                    self.unshown.extend(payload.call_id.map(Cow::into_owned));
                    return Step::default();
                }
                Says::Tool.into()
            }
            ("response_item", "function_call_output" | "custom_tool_call_output") => {
                let call = payload.call_id.as_deref().unwrap_or_default();
                if self.unshown.remove(call) {
                    return Step::default();
                }
                Says::Tool.into()
            }
            _ => Step::default(),
        }
    }

    fn event(&mut self, row: &Line<'_>, payload: Payload<'_>, end: u64) -> Step {
        match payload.kind.as_deref().unwrap_or_default() {
            "task_started" | "turn_started" => {
                self.turn = payload.turn_id.unwrap_or_default().into_owned();
                (self.turn_from, self.unnamed) = (end, 0);
                self.turns.push((self.turn.clone(), end));
                self.says_turns = true;
                self.replies.clear();
                if self.review == Review::Answered {
                    self.review = Review::No;
                }
                Step::default()
            }
            "task_complete" | "turn_complete" | "turn_aborted" => {
                let turn = payload.turn_id.as_deref().unwrap_or(&self.turn);
                Step {
                    id: (!turn.is_empty()).then(|| record_id(&turn_end(turn))),
                    ..Step::default()
                }
            }
            "thread_rolled_back" => Step {
                back: self.roll_back(payload.num_turns.unwrap_or(0), end),
                ..Step::default()
            },
            "entered_review_mode" => {
                self.review = Review::Entered;
                Step::default()
            }
            "exited_review_mode" => {
                self.review = Review::Answered;
                Step::default()
            }
            "user_message" => match self.review {
                Review::Asked => Step::default(),
                review => {
                    if review == Review::Entered {
                        self.review = Review::Asked;
                    }
                    self.user(payload.client_id, None, row, end).into()
                }
            },
            "agent_message" => {
                let text = payload.message.unwrap_or_default().into_owned();
                self.replies.push_back(text);
                Step::default()
            }
            "item_completed" => {
                let item = payload.item.map_or("null", RawValue::get);
                let item: Payload = serde_json::from_str(item).unwrap_or_default();
                match item.kind.as_deref() {
                    Some("UserMessage") => self.user(item.client_id, item.id, row, end).into(),
                    Some("AgentMessage" | "Plan") => self.words(item.id).into(),
                    _ => Step::default(),
                }
            }
            _ => Step::default(),
        }
    }

    /// A message as the model has it: a reply an event just told of, or one in
    /// a file without events.
    fn message(&mut self, row: &Line<'_>, payload: Payload<'_>, end: u64) -> Step {
        let reply = match payload.role.as_deref() {
            Some("assistant") => true,
            Some("user") if !self.has_events => false,
            _ => return Step::default(),
        };
        let content = payload.content.map_or("null", RawValue::get);
        let text = text_of(&serde_json::from_str(content).unwrap_or_default());
        if self.review == Review::Answered && reply {
            self.review = Review::No;
            return self.words(None).into();
        }
        if self.has_events {
            let around = around_plan(&text);
            let told = |told: &String| *told == text || Some(told) == around.as_ref();
            let Some(at) = self.replies.iter().position(told) else {
                return Step::default();
            };
            let whole = self.replies.drain(..=at).next_back() == Some(text);
            let (id, unnamed) = self.name(payload.id);
            return match whole {
                true => Says::Words(id, unnamed),
                false => Says::Around(id, unnamed),
            }
            .into();
        }
        if !reply && injected_context(&text) {
            return Step::default();
        }
        let says = match reply {
            true => self.words(payload.id),
            false => self.user(None, None, row, end),
        };
        if self.looked_over {
            return says.into();
        }
        self.untold.push((end, says));
        Step::default()
    }

    fn words(&mut self, id: Option<Cow<'_, str>>) -> Says {
        let (id, unnamed) = self.name(id);
        Says::Words(id, unnamed)
    }

    fn name(&mut self, id: Option<Cow<'_, str>>) -> (String, bool) {
        if let Some(id) = id {
            return (id.into_owned(), false);
        }
        self.unnamed += 1;
        (format!("{}/{}", self.turn, self.unnamed), true)
    }

    /// A message sent as `client_id`, which is `id` to Codex.
    fn user(
        &mut self,
        client_id: Option<Cow<'_, str>>,
        id: Option<Cow<'_, str>>,
        row: &Line<'_>,
        end: u64,
    ) -> Says {
        if !self.says_turns {
            self.counted += 1;
            self.turn = self.counted.to_string();
            (self.turn_from, self.unnamed) = (end, 0);
        }
        let unnamed = client_id.is_none();
        let (uuid, _) = self.name(client_id.or(id));
        self.sent.push(Sent {
            turn: self.turn.clone(),
            from: self.turn_from,
            back: TakenBack {
                uuid: uuid.clone(),
                at: row.timestamp.as_deref().map(str::to_owned),
            },
        });
        Says::Words(uuid, unnamed)
    }

    /// The last `turns` with a message of the user's are dropped.
    fn roll_back(&mut self, turns: usize, end: u64) -> Option<TakenBack> {
        let mut first = None;
        for _ in 0..turns {
            let Some(last) = self.sent.last() else { break };
            let from = last.from;
            let kept = self.sent.partition_point(|sent| sent.from < from);
            first = self.sent.drain(kept..).next();
        }
        let first = first?;
        self.gone.retain(|(from, _)| *from < first.from);
        self.gone.push((first.from, end));
        self.turns.retain(|(_, from)| *from < first.from);
        Some(first.back)
    }

    /// The first message of the thread, if `line` begins another file of it
    /// that builds on nothing: it went back to before all of it.
    fn began_again(&self, line: &[u8]) -> Option<TakenBack> {
        let path = rollout_by_id(&self.thread)?;
        let mut its_own = false;
        for_each_line(&path, 0, u64::MAX, |first, _| {
            its_own = first.trim_ascii_end() == line.trim_ascii_end();
            false
        })
        .ok()?;
        if its_own {
            return None;
        }
        let (file, base) = look_over(&path).ok()?;
        let parts = base.map(|base| file.parts(base)).unwrap_or_default();
        let mut sent = parts
            .iter()
            .flat_map(|part| {
                part.file
                    .sent
                    .iter()
                    .take_while(|sent| sent.from <= part.kept)
            })
            .chain(&file.sent);
        sent.next().map(|sent| sent.back.clone())
    }

    /// The rollouts this one builds on, the oldest first.
    fn parts(&self, base: Base) -> Vec<Part> {
        let mut parts: Vec<Part> = Vec::new();
        let mut next = Some((base, self.thread.clone()));
        while let Some((base, thread)) = next.take() {
            let path = rollout_by_id(&base.thread_id);
            let Some(path) = path.filter(|path| parts.iter().all(|part| part.path != *path)) else {
                tracing::warn!(rollout = %base.thread_id, "the start of a Codex conversation is not there");
                break;
            };
            let (file, before) = match look_over(&path) {
                Ok(read) => read,
                Err(err) => {
                    tracing::warn!(?err, path = %path.display(), "the start of a Codex conversation could not be read");
                    break;
                }
            };
            next = before.map(|before| (before, file.thread.clone()));
            parts.push(Part {
                path,
                went_back: file.thread == thread,
                file,
                kept: base.end_byte_offset,
            });
        }
        parts.reverse();
        parts
    }
}

impl Part {
    /// The first message of what the thread went back to before.
    fn back(&self) -> Option<TakenBack> {
        let mut sent = self.file.sent.iter().filter(|_| self.went_back);
        let first = sent.find(|sent| sent.from > self.kept);
        first.map(|sent| sent.back.clone())
    }

    fn items(&mut self) -> Vec<ConversationItem> {
        let mut items = Vec::new();
        let read = for_each_line(&self.path, 0, self.kept, |line, end| {
            items.extend(self.file.read(line, end).items);
            true
        });
        if let Err(err) = read {
            tracing::warn!(?err, path = %self.path.display(), "the start of a Codex conversation could not be read");
        }
        items
    }
}

impl FileReader for CodexFile {
    fn look_over(&mut self, line: &[u8], end: u64) -> Option<u64> {
        let step = self.step(line, end);
        let id = step.id;
        if id.is_some() || step.says.is_some() || step.back.is_some() {
            self.steps.insert(end, step);
        }
        self.seen = end;
        id
    }

    fn looked_over(&mut self) {
        self.looked_over = true;
        let untold = std::mem::take(&mut self.untold);
        let untold = untold.into_iter().map(|(end, says)| (end, says.into()));
        self.steps.extend(untold);
    }

    fn read(&mut self, line: &[u8], end: u64) -> Record {
        let step = if end <= self.seen {
            self.steps.remove(&end).unwrap_or_default()
        } else {
            self.step(line, end)
        };
        let mut record = Record {
            id: step.id,
            took_back: step.back.into_iter().collect(),
            ..Record::default()
        };
        let gone = |(from, to): &(u64, u64)| (*from..*to).contains(&end);
        let Some(says) = step.says.filter(|_| !self.gone.iter().any(gone)) else {
            return record;
        };
        if let Says::Began(base) = says {
            let Some(base) = base else {
                record.took_back.extend(self.began_again(line));
                return record;
            };
            for mut part in self.parts(base) {
                record.took_back.extend(part.back());
                record.items.extend(part.items());
            }
            return record;
        }
        let Ok(row) = serde_json::from_slice::<Value>(line) else {
            return record;
        };
        let at = row["timestamp"].as_str().map(str::to_owned);
        let item = match says {
            Says::Words(id, unnamed) => {
                record.unnamed = unnamed;
                words(&row["payload"], id, at)
            }
            Says::Around(id, unnamed) => {
                record.unnamed = unnamed;
                let text = text_of(&row["payload"]["content"]);
                around_plan(&text).map(|text| ConversationItem::AssistantText {
                    text,
                    message_id: Some(id),
                    timestamp: at,
                })
            }
            Says::Tool => Some(tool(&row["payload"], at)),
            Says::Compacted => Some(ConversationItem::Compaction {
                trigger: None,
                pre_tokens: None,
                post_tokens: None,
                timestamp: at,
            }),
            Says::Began(_) => None,
        };
        record.items.extend(item);
        record
    }
}

fn parse(line: &[u8]) -> Option<(Line<'_>, Payload<'_>)> {
    let row: Line = serde_json::from_slice(line).ok()?;
    let payload = row.payload.map_or("null", RawValue::get);
    let payload = serde_json::from_str(payload).unwrap_or_default();
    Some((row, payload))
}

/// The rollout at `path`, looked over, and what it builds on.
fn look_over(path: &Path) -> std::io::Result<(CodexFile, Option<Base>)> {
    let (mut file, mut base) = (CodexFile::new(true), None);
    let len = std::fs::metadata(path)?.len();
    for_each_line(path, 0, len, |line, end| {
        if file.thread.is_empty() {
            base = parse(line).and_then(|(_, payload)| payload.history_base);
        }
        file.look_over(line, end);
        true
    })?;
    file.looked_over();
    Ok((file, base))
}

/// Whether anything is said in the rollout at `path` (blocking).
pub fn codex_says_anything(path: &Path) -> std::io::Result<bool> {
    let (mut file, base) = look_over(path)?;
    let mut says = base.is_some();
    for_each_line(path, 0, file.seen, |line, end| {
        says = says || !file.read(line, end).items.is_empty();
        !says
    })?;
    Ok(says)
}

/// The turns of a thread, for going back to one of them.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CodexTurns {
    /// Their ids, oldest first.
    pub turns: Vec<String>,
    /// The messages of the user's, by their ids in the chat, with their turns.
    pub sent: Vec<(String, String)>,
}

/// The turns of the thread whose rollout is at `path` (blocking).
pub fn codex_turns(path: &Path) -> std::io::Result<CodexTurns> {
    let (file, base) = look_over(path)?;
    let mut parts = base.map(|base| file.parts(base)).unwrap_or_default();
    parts.push(Part {
        path: path.to_owned(),
        kept: file.seen,
        file,
        went_back: false,
    });
    let mut found = CodexTurns::default();
    for part in parts {
        let kept = |from: u64| from <= part.kept;
        let turns = part.file.turns.iter().filter(|(_, from)| kept(*from));
        found.turns.extend(turns.map(|(turn, _)| turn.clone()));
        let sent = part.file.sent.iter().filter(|sent| kept(sent.from));
        found
            .sent
            .extend(sent.map(|sent| (sent.back.uuid.clone(), sent.turn.clone())));
    }
    Ok(found)
}

/// What `row` of a rollout is in the chat, if the rest of the file lets it.
pub fn codex_row_item(row: &str) -> Option<ConversationItem> {
    let row: Value = serde_json::from_str(row).ok()?;
    let payload = &row["payload"];
    let kind = payload["type"].as_str()?;
    match row["type"].as_str()? {
        "response_item" if kind.contains("_call") => Some(tool(payload, None)),
        "response_item" => words(payload, String::new(), None),
        "event_msg" if matches!(kind, "user_message" | "item_completed") => {
            words(payload, String::new(), None)
        }
        _ => None,
    }
}

/// The message or the thought in `payload`, by the id `id`.
fn words(payload: &Value, id: String, at: Option<String>) -> Option<ConversationItem> {
    // Since 0.155 the event carries the message as an item.
    let said = payload.get("item").unwrap_or(payload);
    let kind = said["type"].as_str().unwrap_or_default();
    if kind == "reasoning" {
        let parts = |key: &str| {
            let parts = said[key].as_array().into_iter().flatten();
            let parts: Vec<&str> = parts
                .filter_map(|part| part["text"].as_str())
                .filter(|part| !part.trim().is_empty())
                .collect();
            Some(parts.join("\n\n")).filter(|text| !text.is_empty())
        };
        return Some(ConversationItem::Reasoning {
            item_id: id,
            text: parts("summary").or_else(|| parts("content"))?,
            timestamp: at,
        });
    }
    if kind == "Plan" {
        let plan = said["text"].as_str().unwrap_or_default();
        return (!plan.trim().is_empty()).then(|| ConversationItem::AssistantText {
            text: proposed_plan(plan),
            message_id: Some(id),
            timestamp: at,
        });
    }
    let text = match said["message"].as_str() {
        Some(text) => text.to_owned(),
        None => text_of(&said["content"]),
    };
    let questions = async_questions(said);
    if !questions.is_empty() {
        return Some(ConversationItem::AssistantQuestions {
            text,
            questions,
            is_async: true,
            item_id: Some(id),
            timestamp: at,
        });
    }
    let user = kind == "user_message" || kind == "UserMessage" || said["role"] == "user";
    if !user {
        return (!text.trim().is_empty()).then_some(ConversationItem::AssistantText {
            text,
            message_id: Some(id),
            timestamp: at,
        });
    }
    let text = match text.trim() {
        // Only pictures were sent.
        "" if said.to_string().contains("image") => "[Image]".into(),
        "" => return None,
        _ => text,
    };
    Some(ConversationItem::UserMessage {
        text,
        uuid: Some(id),
        receipt_uuid: None,
        message_id: None,
        timestamp: at,
    })
}

/// The text of a message's `content`: parts like
/// `{"type": "input_text" | "output_text" | "text", "text": "…"}`.
fn text_of(content: &Value) -> String {
    match content {
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect(),
        Value::String(text) => text.clone(),
        _ => String::new(),
    }
}

/// What a reply says around the plan it proposes, as Codex shows it.
fn around_plan(text: &str) -> Option<String> {
    let (before, rest) = text.split_once("<proposed_plan>")?;
    let (_, after) = rest.split_once("</proposed_plan>")?;
    let after = after.strip_prefix('\n').unwrap_or(after);
    Some(format!("{before}{after}"))
}

/// A user-role item Codex wrote itself (the folder, the date, AGENTS.md): sent
/// to the model with the prompt, never typed by anyone.
pub fn injected_context(text: &str) -> bool {
    [
        "<environment_context",
        "<user_instructions",
        "# AGENTS.md instructions for",
    ]
    .iter()
    .any(|start| text.trim_start().starts_with(start))
}

/// A tool's call or its output.
fn tool(payload: &Value, timestamp: Option<String>) -> ConversationItem {
    let text = |key: &str| payload[key].as_str().unwrap_or_default();
    let id = text("call_id").to_owned();
    if text("type").ends_with("_output") {
        let (content, is_error) = output_text(&payload["output"]);
        return ConversationItem::ToolResult {
            tool_use_id: id,
            content,
            is_error,
            timestamp,
        };
    }
    let name = payload["name"].as_str().unwrap_or("tool").to_owned();
    let input = if text("type") == "custom_tool_call" {
        // The raw "*** Begin Patch …" of `apply_patch`, which is no JSON.
        match name.as_str() {
            "apply_patch" => patch_input(text("input")),
            _ => json!({ "input": text("input") }),
        }
    } else {
        // `arguments` is JSON in a string.
        let input = &payload["arguments"];
        let parsed = input.as_str().and_then(|s| serde_json::from_str(s).ok());
        let input: Value = parsed.unwrap_or_else(|| input.clone());
        let patch = ["input", "patch"]
            .iter()
            .find_map(|key| input[key].as_str());
        match patch.or(input.as_str()) {
            Some(patch) if name == "apply_patch" => patch_input(patch),
            _ => input,
        }
    };
    ConversationItem::ToolUse {
        id,
        name,
        input,
        timestamp,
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
                _ => (text.clone(), false),
            }
        }
        Value::Object(map) => of_object(map),
        Value::Null => (String::new(), false),
        other => (other.to_string(), false),
    }
}

#[cfg(test)]
pub(super) mod tests;
