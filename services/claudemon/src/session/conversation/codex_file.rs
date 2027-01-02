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
//! if it went back to its start. A fork does the same. [`Conversation`] puts
//! all of them one behind the other, with what was left behind.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::Value;
use workspacer_kernel::user_request::is_only_tags;

use super::file::{for_each_line, record_id, FilePlace, FileReader, Record, TakenBack};
use super::import::PART_BYTES;
use super::turns::Turn;
use super::ConversationItem;
use crate::providers::codex::{async_questions, proposed_plan};
use crate::providers::codex_rollout::{
    not_unpacked, rollout_by_id, rollouts_named, rollouts_of_thread,
};
pub(super) use tools::has_more;
use tools::{as_sent, shown, tool, Answer, ItemSays, Tools, ENDED, STARTED, TOOLS};
pub use tools::{call_key, Told};

/// The record that ends `turn`, by which the last one a driver heard and the
/// last one a fork keeps are found in a file.
pub fn turn_end(turn: &str) -> String {
    format!("end:{turn}")
}

#[derive(Deserialize)]
struct Line<'a> {
    #[serde(borrow, default)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(rename = "type", borrow, default)]
    kind: Option<Cow<'a, str>>,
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
    #[serde(borrow)]
    namespace: Option<Cow<'a, str>>,
    #[serde(borrow)]
    arguments: Option<&'a RawValue>,
    #[serde(borrow)]
    output: Option<&'a RawValue>,
    #[serde(borrow)]
    aggregated_output: Option<Cow<'a, str>>,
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
#[derive(Clone)]
enum Says {
    /// A message or a thought, with its id, and whether a driver would have
    /// heard it under another ([`Record::unnamed`]).
    Words(String, bool),
    /// A reply around a proposed plan, which is told by itself; the same.
    Around(String, bool),
    /// A tool's call or its output.
    Tool,
    /// How calls went, as these items of the app-server's.
    Went(Vec<Value>),
    /// The app-server's item on the line, and whether the call is not shown
    /// yet; and all that a command said, if the item lacks some of it.
    Item(bool, Option<String>),
    Compacted,
}

/// What a line comes to.
#[derive(Clone, Default)]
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

/// Turns that were dropped again, from the end of their first line up to that
/// of the record that dropped them, and when that was.
struct Gone {
    from: u64,
    to: u64,
    at: Option<String>,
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
    tools: Tools,
    review: Review,
    /// Replies an event told of, whose `response_item` comes next: by the
    /// [`record_id`] of what they say, the numbers of those that say it.
    replies: HashMap<u64, VecDeque<usize>>,
    /// How many of them there were, and how many are over.
    told: usize,
    over: usize,
    sent: Vec<Sent>,
    /// The turns, and where each one's first line ends.
    turns: Vec<(String, u64)>,
    /// Where the first line ends of each turn there ever was, and its time.
    begins: Vec<(u64, Option<String>)>,
    /// A later one ends later too.
    gone: Vec<Gone>,
    /// It has the end of a call that one of its earlier files begins.
    ends_others: bool,
    /// What the lines looked over come to, by where they end.
    steps: HashMap<u64, Step>,
    /// Up to where the file was looked over.
    seen: u64,
    /// It goes on behind that, with a line that is not whole.
    is_cut: bool,
    looked_over: bool,
    /// It has events. One without shows the messages the model has.
    has_events: bool,
    untold: Vec<(u64, Says)>,
    /// The caller has what is told in the turns up to the last that the chat
    /// knows, so those need not be looked over.
    has_earlier: bool,
    /// Only its last turns are looked over; whether a message of the user's told
    /// by now which form its calls have; and whether anything in them cannot be
    /// told without what is before.
    is_late: bool,
    knows_form: bool,
    lacks_before: bool,
}

impl CodexFile {
    pub fn new(child: bool) -> Self {
        Self {
            alone: child,
            ..Self::default()
        }
    }

    /// For a caller that read the whole of the file before.
    pub fn read_before() -> Self {
        Self {
            has_earlier: true,
            ..Self::default()
        }
    }

    /// That of its last turns only, looked over from a line that begins one.
    fn of_last_turns() -> Self {
        Self {
            // It has one, which is not read.
            thread: "its own".into(),
            has_events: true,
            says_turns: true,
            is_late: true,
            ..Self::new(true)
        }
    }

    /// Take in the next line of the file.
    fn step(&mut self, line: &[u8], end: u64) -> Step {
        let Some((row, payload)) = parse(line) else {
            return Step::default();
        };
        let (begun, gone) = (self.begins.len(), self.gone.len());
        let step = self.say_step(row.kind.as_deref().unwrap_or_default(), payload, end);
        let at = || row.timestamp.as_deref().map(str::to_owned);
        if self.begins.len() > begun {
            self.begins.last_mut().expect("one more").1 = at();
        }
        if step.back.is_some() && self.gone.len() <= gone + 1 {
            self.gone.last_mut().expect("what was dropped").at = at();
        }
        step
    }

    fn say_step(&mut self, row: &str, payload: Payload<'_>, end: u64) -> Step {
        let kind = payload.kind.as_deref().unwrap_or_default();
        let is_call =
            row == "compacted" || kind.contains("tool_call") || kind.contains("function_call");
        self.lacks_before |= self.is_late && !self.knows_form && is_call;
        match (row, kind) {
            // A copied history has its original's too.
            ("session_meta", _) if self.thread.is_empty() => {
                self.thread = payload.id.as_deref().unwrap_or_default().to_owned();
                if let Some(base) = payload.history_base.filter(|_| !self.alone) {
                    self.tools = calls_before(&base);
                }
                Step::default()
            }
            ("compacted", _) => {
                if !self.tools.has_items {
                    self.tools.told.compacted(&self.turn, None);
                }
                Says::Compacted.into()
            }
            ("event_msg", _) => {
                if !std::mem::replace(&mut self.has_events, true) {
                    // The events name them from the start.
                    self.untold.clear();
                    self.sent.clear();
                    self.begins.clear();
                    self.counted = 0;
                }
                self.event(payload, end)
            }
            ("response_item", "message") => self.message(payload, end),
            ("response_item", "reasoning") => self.words(payload.id).into(),
            ("response_item", "function_call" | "custom_tool_call") => {
                let name = payload.name.as_deref().unwrap_or_default();
                let id = payload.call_id.as_deref().unwrap_or_default();
                let namespace = payload.namespace.as_deref().unwrap_or_default();
                let arguments = payload.arguments.map_or("null", RawValue::get);
                let arguments: String = serde_json::from_str(arguments).unwrap_or_default();
                let call = (self.turn.as_str(), id);
                match self.tools.call(call, name, namespace, &arguments) {
                    true => Says::Tool.into(),
                    false => Step::default(),
                }
            }
            ("response_item", "function_call_output" | "custom_tool_call_output") => {
                let call = payload.call_id.as_deref().unwrap_or_default();
                let output = payload.output.map_or("null", RawValue::get);
                self.lacks_before |= self.is_late && !self.tools.has_called(&self.turn, call);
                match self.tools.output((&self.turn, call), output, end) {
                    Answer::Item(item) => Says::Went(vec![item]).into(),
                    Answer::Output => Says::Tool.into(),
                    Answer::More(line, said) => {
                        let step = self.steps.get_mut(&line);
                        // Where that was read before, it is in the chat.
                        if let Some(Says::Item(_, all)) = step.and_then(|step| step.says.as_mut()) {
                            *all = Some(said);
                        }
                        Step::default()
                    }
                    Answer::Nothing => Step::default(),
                }
            }
            _ => Step::default(),
        }
    }

    fn event(&mut self, payload: Payload<'_>, end: u64) -> Step {
        match payload.kind.as_deref().unwrap_or_default() {
            "task_started" | "turn_started" => {
                self.turn = payload.turn_id.unwrap_or_default().into_owned();
                (self.turn_from, self.unnamed) = (end, 0);
                self.turns.push((self.turn.clone(), end));
                self.begins.push((end, None));
                self.says_turns = true;
                self.replies.clear();
                if self.review == Review::Answered {
                    self.review = Review::No;
                }
                Step::default()
            }
            "task_complete" | "turn_complete" | "turn_aborted" => {
                let turn = payload.turn_id.as_deref().unwrap_or(&self.turn);
                let id = (!turn.is_empty()).then(|| record_id(&turn_end(turn)));
                let left = self.tools.turn_ended();
                Step {
                    id,
                    says: (!left.is_empty()).then_some(Says::Went(left)),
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
                    (self.tools.has_items, self.knows_form) = (false, true);
                    if let Some(text) = payload.message.filter(|_| payload.client_id.is_none()) {
                        self.tools.told.sent(&self.turn, &text);
                    }
                    self.user(payload.client_id, None, end).into()
                }
            },
            "agent_message" => {
                let text = record_id(&payload.message.unwrap_or_default());
                self.told += 1;
                self.replies.entry(text).or_default().push_back(self.told);
                Step::default()
            }
            "item_completed" => {
                let item = payload.item.map_or("null", RawValue::get);
                let item: Payload = serde_json::from_str(item).unwrap_or_default();
                match item.kind.as_deref() {
                    Some("UserMessage") => {
                        (self.tools.has_items, self.knows_form) = (true, true);
                        self.user(item.client_id, item.id, end).into()
                    }
                    Some("AgentMessage" | "Plan") => self.words(item.id).into(),
                    Some(kind) if TOOLS.contains(&kind) => {
                        let turn = payload.turn_id.as_deref().unwrap_or(&self.turn);
                        let id = item.id.as_deref().unwrap_or_default();
                        let is_here = self.turns.iter().rev().any(|(known, _)| known == turn);
                        self.ends_others |= !is_here && !self.tools.knows(turn, id);
                        let said = item.aggregated_output.map(Cow::into_owned);
                        let said = (kind == "CommandExecution").then(|| said.unwrap_or_default());
                        let (says, all) = self.tools.item((turn, id), said, end);
                        match says {
                            ItemSays::All => Says::Item(true, all).into(),
                            ItemSays::Result => Says::Item(false, all).into(),
                            // Where that was read before, it is in the chat.
                            ItemSays::Instead(line) => match self.steps.remove(&line) {
                                Some(_) => Says::Item(false, all).into(),
                                None => Step::default(),
                            },
                            ItemSays::Nothing => Step::default(),
                        }
                    }
                    Some("ContextCompaction") => {
                        let turn = payload.turn_id.as_deref().unwrap_or(&self.turn);
                        let id = item.id.as_deref().unwrap_or_default();
                        self.tools.told.compacted(turn, Some(id));
                        Step::default()
                    }
                    _ => Step::default(),
                }
            }
            _ => Step::default(),
        }
    }

    /// A message as the model has it: a reply an event just told of, or one in
    /// a file without events.
    fn message(&mut self, payload: Payload<'_>, end: u64) -> Step {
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
            let whole = self.told_of(&text);
            let around = around.and_then(|around| self.told_of(&around));
            let Some(at) = whole.into_iter().chain(around).min() else {
                return Step::default();
            };
            self.over = at;
            let whole = whole == Some(at);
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
            false => self.user(None, None, end),
        };
        if self.looked_over {
            return says.into();
        }
        self.untold.push((end, says));
        Step::default()
    }

    /// The number of the next reply that says `text`, if an event told of one.
    fn told_of(&mut self, text: &str) -> Option<usize> {
        let told = self.replies.get_mut(&record_id(text))?;
        while told.front().is_some_and(|at| *at <= self.over) {
            told.pop_front();
        }
        told.front().copied()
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
        end: u64,
    ) -> Says {
        if !self.says_turns {
            self.counted += 1;
            self.turn = self.counted.to_string();
            (self.turn_from, self.unnamed) = (end, 0);
            self.begins.push((end, None));
        }
        let unnamed = client_id.is_none() && id.is_none();
        let (uuid, _) = self.name(client_id.or(id));
        self.sent.push(Sent {
            turn: self.turn.clone(),
            from: self.turn_from,
            back: TakenBack {
                uuid: uuid.clone(),
                at: None,
                with: None,
            },
        });
        Says::Words(uuid, unnamed)
    }

    /// The last `turns` with a message of the user's are dropped.
    fn roll_back(&mut self, turns: usize, end: u64) -> Option<TakenBack> {
        let mut first = None;
        for _ in 0..turns {
            let Some(last) = self.sent.last() else {
                self.lacks_before |= self.is_late;
                break;
            };
            let from = last.from;
            let kept = self.sent.partition_point(|sent| sent.from < from);
            first = self.sent.drain(kept..).next();
        }
        let first = first?;
        let gone = self.gone.partition_point(|gone| gone.from < first.from);
        self.gone.truncate(gone);
        self.gone.push(Gone {
            from: first.from,
            to: end,
            at: None,
        });
        let turns = self.turns.partition_point(|(_, from)| *from < first.from);
        self.turns.truncate(turns);
        Some(first.back)
    }

    /// When the turn of the line that ends at `end` was dropped, if it was.
    fn gone(&self, end: u64) -> Option<&Gone> {
        let gone = self.gone.partition_point(|gone| gone.from <= end);
        self.gone[..gone].last().filter(|gone| end < gone.to)
    }

    /// What `line` says as `step`.
    fn say(&self, step: Step, line: &[u8]) -> Record {
        let mut record = Record {
            id: step.id,
            ..Record::default()
        };
        let Some(says) = step.says else {
            return record;
        };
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
                    error: None,
                })
            }
            Says::Tool => tool(&row["payload"], at),
            Says::Went(items) => {
                let items = items.iter().flat_map(|item| shown(ENDED, item, at.clone()));
                record.items.extend(items);
                None
            }
            Says::Item(begins, all) => {
                let mut item = as_sent(&row["payload"]["item"]).unwrap_or_default();
                if let Some(all) = all {
                    item["aggregatedOutput"] = Value::String(all);
                }
                if begins {
                    record.items.extend(shown(STARTED, &item, at.clone()));
                }
                record.items.extend(shown(ENDED, &item, at));
                None
            }
            Says::Compacted => Some(ConversationItem::Compaction {
                trigger: None,
                pre_tokens: None,
                post_tokens: None,
                timestamp: at,
            }),
        };
        record.items.extend(item);
        record
    }
}

/// How a rollout begins.
#[derive(Default)]
struct Opening {
    line: Vec<u8>,
    thread: String,
    at: Option<String>,
    base: Option<Base>,
}

impl Opening {
    fn read(path: &Path) -> std::io::Result<Self> {
        let mut it = Self::default();
        for_each_line(path, 0, u64::MAX, |line, _| {
            let Some((row, payload)) = parse(line) else {
                return true;
            };
            if row.kind.as_deref() != Some("session_meta") {
                return true;
            }
            it = Self {
                line: line.trim_ascii_end().to_owned(),
                thread: payload.id.unwrap_or_default().into_owned(),
                at: row.timestamp.map(Cow::into_owned),
                base: payload.history_base,
            };
            false
        })?;
        Ok(it)
    }
}

/// The rollouts of a conversation, the oldest first, with how much of each is
/// in it.
type Chain = Vec<(PathBuf, u64)>;

/// The rollouts looked up so far, by the ids they are named by.
#[derive(Default)]
struct Rollouts {
    known: HashMap<String, Option<Rc<(PathBuf, Opening)>>>,
    /// The files of each thread, the oldest first.
    of_threads: HashMap<String, Rc<Vec<(PathBuf, Opening)>>>,
    /// What was looked for, whatever came of it.
    ids: HashSet<String>,
    /// One is missing, or not all of it is there.
    lacks: bool,
}

/// How the other rollouts stood that a conversation has, or had, when its chat
/// was settled.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Others {
    /// What they are named by.
    ids: Vec<String>,
    /// Which ones there were, and the [`stamp`] of each.
    were: u64,
    /// Not all of them were there and read from the first line to the end, or not
    /// its own. The stamp of that.
    lacks_at: Option<u64>,
}

impl Others {
    /// Whether all rollouts stand as they did, for the one at `path` (blocking).
    pub(super) fn are_as_they_were(&self, path: &Path) -> bool {
        self.lacks_at.is_none_or(|own| own == stamp(path))
            && Stands::of(path, &self.ids).others == self.were
    }

    /// What they are named by.
    pub(super) fn names(&self) -> &[String] {
        &self.ids
    }

    /// [`Conversation::is_whole`] of when they were read.
    pub(super) fn were_whole(&self) -> bool {
        self.lacks_at.is_none()
    }

    /// Its own rollout was not read to its end since.
    pub(super) fn lack_more(&mut self) {
        self.lacks_at = Some(0);
    }
}

/// Changes with the file at `path`, and is 0 for one that cannot be read. One
/// that was broken can be as long as it is once it is right.
fn stamp(path: &Path) -> u64 {
    let file = std::fs::File::open(path).and_then(|file| file.metadata());
    file.map_or(0, |file| {
        record_id(&format!("{} {:?}", file.len(), file.modified().ok()))
    })
}

/// How the rollouts of a conversation stand.
struct Stands {
    /// Those but its own.
    others: u64,
    own: u64,
    /// The names of them all, and of those that are compressed.
    names: Vec<PathBuf>,
    packed: Vec<PathBuf>,
}

impl Stands {
    /// Those named by `ids`, for the one at `path`.
    fn of(path: &Path, ids: &[String]) -> Self {
        let name = |path: &Path| path.file_name().map(PathBuf::from);
        let (mut all, mut names, mut packed) = (Vec::new(), Vec::new(), Vec::new());
        for other in rollouts_named(ids) {
            if name(&other) == name(path) {
                continue;
            }
            all.push((name(&other), stamp(&other)));
            match other.extension().is_some_and(|ext| ext == "zst") {
                true => packed.extend(name(&other.with_extension(""))),
                false => names.extend(name(&other)),
            }
        }
        // One that Codex moved to another folder is the same.
        all.sort();
        all.dedup();
        Self {
            others: record_id(&format!("{all:?}")),
            own: stamp(path),
            names,
            packed,
        }
    }

    fn has_more_than(&self, found: &Found) -> bool {
        self.names.iter().any(|name| !found.names.contains(name))
    }
}

/// What a search came to for the conversation of a rollout.
struct Found {
    /// Its own is the last.
    chain: Chain,
    /// With what their threads had before they went back: how much of each,
    /// and its [`Part::left_at`].
    all: Vec<(PathBuf, u64, Option<String>)>,
    /// Why not all of it could be read.
    problem: Option<String>,
    /// [`Rollouts::ids`], and the names of the files that were there.
    ids: Vec<String>,
    names: HashSet<PathBuf>,
    /// Some of it is missing.
    lacks: bool,
}

impl Found {
    fn of(path: &Path) -> std::io::Result<Self> {
        let mut rollouts = Rollouts::default();
        let opening = rollouts.open(path)?;
        let (chain, problem) = rollouts.chain(path, opening.base.as_ref());
        let mut all: Vec<(PathBuf, u64, Option<String>)> = Vec::new();
        let mut seen = HashSet::new();
        for (path, kept) in chain.iter().rev() {
            let opening = rollouts.open(path)?;
            let mut had = Chain::new();
            rollouts.had_before(&opening, &mut seen, &mut had);
            let mut of_it = Vec::<(PathBuf, u64, Option<String>)>::new();
            for (path, until) in had.into_iter().chain([(path.clone(), *kept)]) {
                match of_it.iter_mut().find(|(known, ..)| *known == path) {
                    Some((_, known, _)) => *known = until.max(*known),
                    None => of_it.push((path, until, opening.at.clone())),
                }
            }
            // One that a later thread builds on has more of it than that.
            for (path, until, left_at) in of_it.into_iter().rev() {
                match all.iter_mut().find(|(known, ..)| *known == path) {
                    Some((_, known, _)) => *known = until.max(*known),
                    None => all.push((path, until, left_at)),
                }
            }
        }
        all.reverse();
        let of_threads = rollouts.of_threads.values().flat_map(|files| files.iter());
        let files = rollouts.known.values().flatten().map(|file| &**file);
        let names = of_threads
            .chain(files)
            .filter_map(|(path, _)| path.file_name());
        let names = names.map(PathBuf::from).collect();
        let mut ids: Vec<String> = rollouts.ids.into_iter().collect();
        ids.sort();
        Ok(Self {
            chain,
            all,
            lacks: rollouts.lacks || problem.is_some(),
            problem,
            ids,
            names,
        })
    }
}

impl Rollouts {
    fn open(&mut self, path: &Path) -> std::io::Result<Opening> {
        let opening = Opening::read(path)?;
        self.lacks |= opening.line.is_empty();
        Ok(opening)
    }

    /// The rollout `id`, or why it is there and cannot be read.
    fn find(&mut self, id: &str) -> Result<Option<Rc<(PathBuf, Opening)>>, String> {
        if let Some(known) = self.known.get(id) {
            return Ok(known.clone());
        }
        self.ids.insert(id.to_owned());
        let found = match rollout_by_id(id) {
            Some(path) => match self.open(&path) {
                Ok(opening) => Some(Rc::new((path, opening))),
                Err(err) => return Err(err.to_string()),
            },
            None => match not_unpacked(id) {
                Some(why) => return Err(why),
                None => None,
            },
        };
        self.known.insert(id.to_owned(), found.clone());
        Ok(found)
    }

    /// What the rollout at `path` builds on, and itself; and why there may be
    /// more before that. One that is gone is left out with those before it.
    fn chain(&mut self, path: &Path, base: Option<&Base>) -> (Chain, Option<String>) {
        let mut chain = vec![(path.to_owned(), u64::MAX)];
        let (mut next, mut problem) = (base.cloned(), None);
        while let Some(base) = next.take() {
            let found = self.find(&base.thread_id);
            let Some(found) = found.unwrap_or_else(|why| {
                problem = Some(format!("the conversation it was forked from: {why}"));
                None
            }) else {
                self.lacks = true;
                if problem.is_none() {
                    tracing::warn!(rollout = %base.thread_id, "the start of a Codex conversation is not there");
                }
                break;
            };
            let (path, opening) = &*found;
            let len = std::fs::metadata(path).map_or(0, |file| file.len());
            self.lacks |= len < base.end_byte_offset;
            if chain.iter().any(|(known, _)| known == path) {
                self.lacks = true;
                break;
            }
            next.clone_from(&opening.base);
            chain.push((path.clone(), base.end_byte_offset));
        }
        chain.reverse();
        (chain, problem)
    }

    fn of_thread(&mut self, thread: &str) -> Rc<Vec<(PathBuf, Opening)>> {
        if let Some(known) = self.of_threads.get(thread) {
            return known.clone();
        }
        self.ids.insert(thread.to_owned());
        let mut files = Vec::new();
        for path in rollouts_of_thread(thread) {
            match self.open(&path) {
                Ok(opening) => files.push((path, opening)),
                Err(_) => self.lacks = true,
            }
        }
        let files = Rc::new(files);
        self.of_threads.insert(thread.to_owned(), files.clone());
        files
    }

    /// Add to `all` what the thread of the rollout that begins with `opening`
    /// had before it went on in that, and what those rollouts build on, whose
    /// threads may have gone back before too. `seen`: the ones looked at.
    fn had_before(&mut self, opening: &Opening, seen: &mut HashSet<PathBuf>, all: &mut Chain) {
        if opening.thread.is_empty() {
            return;
        }
        for (earlier, its) in self.of_thread(&opening.thread).iter() {
            if its.line == opening.line {
                break;
            }
            if !seen.insert(earlier.clone()) {
                continue;
            }
            for (path, until) in self.chain(earlier, its.base.as_ref()).0 {
                if path != *earlier {
                    match self.open(&path) {
                        Ok(opening) => self.had_before(&opening, seen, all),
                        Err(_) => self.lacks = true,
                    }
                }
                all.push((path, until));
            }
        }
    }
}

/// The calls of the conversation before a rollout that builds on `base`.
fn calls_before(base: &Base) -> Tools {
    let mut tools = Tools::default();
    let mut rollouts = Rollouts::default();
    let Ok(Some(last)) = rollouts.find(&base.thread_id) else {
        return tools;
    };
    let (mut chain, _) = rollouts.chain(&last.0, last.1.base.as_ref());
    if let Some(last) = chain.last_mut() {
        last.1 = base.end_byte_offset;
    }
    for (path, kept) in chain {
        match look_over(&path, tools.clone(), kept, kept) {
            Ok((_, known)) => tools = known,
            Err(err) => {
                tracing::warn!(?err, rollout = %path.display(), "the start of a Codex conversation could not be read");
            }
        }
    }
    tools
}

/// A rollout of a [`Conversation`].
struct Part {
    path: PathBuf,
    file: CodexFile,
    /// The conversation has it up to here...
    kept: u64,
    /// ...and had it up to here.
    until: u64,
    /// When it left the rest of that.
    left_at: Option<String>,
    /// How far it was read.
    at: u64,
}

impl Part {
    /// Where the end `tip` of a turn is that the conversation has.
    fn end_of(&self, tip: u64) -> Option<u64> {
        let ends = self.file.steps.iter();
        let ends = ends.filter(|(end, step)| step.id == Some(tip) && **end <= self.kept);
        let ends = ends.filter(|(end, _)| self.file.gone(**end).is_none());
        ends.map(|(end, _)| *end).max()
    }

    /// Read on in `turn`, for `most` items or so. `false` when that was the end
    /// of this and the turn can go on in the next one.
    fn read(&mut self, turn: &mut Turn, most: usize) -> std::io::Result<bool> {
        let left_at = &self.left_at;
        let (file, kept, from) = (&self.file, self.kept, self.at);
        let (mut at, mut is_all) = (from, false);
        for_each_line(&self.path, from, self.until, |line, end| {
            let dropped = file.gone(end).map(|gone| gone.at.clone());
            let dropped = dropped.or((end > kept).then(|| left_at.clone()));
            let begins = file.begins.binary_search_by_key(&end, |(from, _)| *from);
            if !turn.is_nothing() && (begins.is_ok() || dropped.is_some() != turn.gone.is_some()) {
                is_all = true;
                return false;
            }
            at = end;
            turn.gone = dropped;
            if let Ok(begins) = begins {
                turn.begun = true;
                turn.at = file.begins[begins].1.as_deref().and_then(time_in);
            }
            let step = file.steps.get(&end).cloned().unwrap_or_default();
            let record = file.say(step, line);
            let items = record.items.into_iter();
            turn.items.extend(items.map(|item| (item, record.unnamed)));
            turn.over = record.id;
            is_all = turn.over.is_some() || turn.items.len() >= most || {
                most < usize::MAX && !turn.items.is_empty() && end >= from + PART_BYTES
            };
            !is_all
        })?;
        self.at = at;
        Ok(is_all)
    }
}

/// A thread's conversation as its rollouts have it, and what of each was left
/// behind as the thread went back, at its place.
pub struct Conversation {
    parts: Vec<Part>,
    /// Which one is read now.
    nth: usize,
    /// Why it may have begun earlier than this does.
    pub(super) problem: Option<String>,
    /// Every rollout of it was read from its first line to its end, and the
    /// first of them builds on no other. Else nothing proves that what the chat
    /// has is not in it any more, and nothing may go from there.
    pub(super) is_whole: bool,
    /// How the others stand, if they were read.
    pub(super) others: Option<Others>,
    /// It begins behind the turn that was asked for.
    pub(super) is_behind: bool,
}

impl Conversation {
    /// That of the rollout at `path`: what comes after the end `tip` of a turn,
    /// if that is in it, or else all. `has_earlier`: the caller has what is told
    /// in the turns before that.
    pub(super) fn of(path: &Path, tip: Option<u64>, has_earlier: bool) -> std::io::Result<Self> {
        if let Some(tip) = tip {
            // Usually it is in the last one, and nothing was left since. Nor is
            // there anything before it that matters.
            let behind = |file: CodexFile| {
                let mut own = Part::new(path, file, u64::MAX);
                own.at = own.end_of(tip).filter(|_| !own.file.ends_others)?;
                // What is behind that turn is in no other.
                Some(Self {
                    is_whole: !own.file.is_cut,
                    parts: vec![own],
                    nth: 0,
                    problem: None,
                    others: None,
                    is_behind: true,
                })
            };
            let from = has_earlier.then(|| turn_of(path, tip));
            if let Some(from) = from.transpose()?.flatten() {
                let file = look_over_from(path, from)?;
                if let Some(it) = behind(file).filter(|it| !it.parts[0].file.lacks_before) {
                    return Ok(it);
                }
            }
            let (file, _) = look_over(path, Tools::default(), u64::MAX, u64::MAX)?;
            if let Some(it) = behind(file) {
                return Ok(it);
            }
        }
        let mut it = Self::whole(path)?;
        let ends = it.parts.iter().enumerate().rev();
        let end = tip.and_then(|tip| {
            let mut ends = ends.filter_map(|(nth, part)| Some((nth, part.end_of(tip)?)));
            ends.next()
        });
        if let Some((nth, at)) = end {
            (it.nth, it.parts[nth].at, it.is_behind) = (nth, at, true);
        }
        Ok(it)
    }

    fn whole(path: &Path) -> std::io::Result<Self> {
        let mut found = Found::of(path)?;
        let mut stands = Stands::of(path, &found.ids);
        // What was away for the search may be back: as they stand now, nothing
        // would tell the next one that it was missed.
        while found.lacks || stands.has_more_than(&found) {
            let ids = std::mem::replace(&mut found, Found::of(path)?).ids;
            if found.ids == ids {
                break;
            }
            stands = Stands::of(path, &found.ids);
        }
        let Found {
            chain,
            all,
            problem,
            ids,
            lacks,
            ..
        } = found;
        let is_read = |name: &PathBuf| all.iter().any(|(path, ..)| path.ends_with(name));
        let mut is_whole = !lacks && stands.packed.iter().all(is_read);
        let (mut parts, mut tools) = (Vec::new(), Tools::default());
        for (path, until, left_at) in all {
            let kept = chain.iter().find(|(kept, _)| *kept == path);
            let kept = kept.map_or(0, |(_, kept)| *kept);
            match look_over(&path, tools.clone(), kept, until) {
                Ok((file, known)) => {
                    if kept > 0 {
                        tools = known;
                    }
                    is_whole &= !file.is_cut;
                    parts.push(Part {
                        left_at,
                        ..Part::new(&path, file, kept)
                    });
                }
                Err(err) if kept > 0 => return Err(err),
                Err(err) => {
                    is_whole = false;
                    if err.kind() == std::io::ErrorKind::NotFound {
                        // It may come back as it was.
                        stands.others = 0;
                    }
                    tracing::warn!(?err, rollout = %path.display(), "what a Codex thread left behind could not be read");
                }
            }
        }
        Ok(Self {
            parts,
            nth: 0,
            problem,
            is_whole,
            others: Some(Others {
                ids,
                were: stands.others,
                lacks_at: (!is_whole).then_some(stands.own),
            }),
            is_behind: false,
        })
    }

    /// The chat was read from these `files` before: with one of them missing it is
    /// not whole either.
    pub(super) fn is_to_have<'a>(
        &mut self,
        files: impl Iterator<Item = &'a FilePlace>,
    ) -> std::io::Result<()> {
        let mut missing: Vec<_> = files.filter(|file| file.end > 0).collect();
        for part in &self.parts {
            let mut file = std::fs::File::open(&part.path)?;
            let len = file.metadata()?.len();
            missing.retain(|known| !known.is_in(&mut file, len));
        }
        if !missing.is_empty() {
            self.is_whole = false;
            // Its own is the last.
            if let Some((others, own)) = self.others.as_mut().zip(self.parts.last()) {
                others.lacks_at.get_or_insert_with(|| stamp(&own.path));
            }
        }
        Ok(())
    }

    /// The next turn, or `most` items or so of it.
    pub(super) fn next(&mut self, most: usize) -> std::io::Result<Option<Turn>> {
        let mut turn = Turn::default();
        while let Some(part) = self.parts.get_mut(self.nth) {
            if part.read(&mut turn, most)? {
                break;
            }
            if self.nth + 1 == self.parts.len() {
                break;
            }
            self.nth += 1;
        }
        Ok((!turn.is_nothing()).then_some(turn))
    }

    /// Where it is, and back to there.
    pub(super) fn place(&self) -> (usize, u64) {
        let part = self.parts.get(self.nth);
        (self.nth, part.map_or(0, |part| part.at))
    }

    pub(super) fn go_to(&mut self, (nth, at): (usize, u64)) {
        self.nth = nth;
        for part in &mut self.parts[nth..] {
            part.at = 0;
        }
        self.parts[nth].at = at;
    }

    /// How far its own rollout was read.
    pub(super) fn end(&self) -> u64 {
        let own = self.parts.last();
        let own = own.filter(|_| self.nth + 1 == self.parts.len());
        own.map_or(0, |own| own.at)
    }

    /// The end of the turn `tip` in its own rollout.
    pub(super) fn own_end_of(&self, tip: u64) -> Option<u64> {
        self.parts.last()?.end_of(tip)
    }

    pub(super) fn told(&self) -> Told {
        let mut told = Told::default();
        for part in &self.parts {
            told.add(&part.file.tools.told);
        }
        told
    }
}

impl Part {
    fn new(path: &Path, file: CodexFile, kept: u64) -> Self {
        Self {
            path: path.to_owned(),
            kept: kept.min(file.seen),
            until: file.seen,
            left_at: None,
            file,
            at: 0,
        }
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

    fn names_turns(&self) -> bool {
        true
    }

    fn conversation(&self, path: &Path, tip: Option<u64>) -> std::io::Result<Option<Conversation>> {
        // Of a subagent's chat no driver hears.
        match self.alone {
            true => Ok(None),
            false => Conversation::of(path, tip, self.has_earlier).map(Some),
        }
    }

    fn read(&mut self, line: &[u8], end: u64) -> Record {
        let step = if end <= self.seen {
            self.steps.remove(&end).unwrap_or_default()
        } else {
            self.step(line, end)
        };
        let took_back = step.back.clone().into_iter().collect();
        let gone = self.gone(end).is_some();
        let says = step.says.filter(|_| !gone);
        let record = self.say(Step { says, ..step }, line);
        Record {
            took_back,
            ..record
        }
    }
}

fn parse(line: &[u8]) -> Option<(Line<'_>, Payload<'_>)> {
    let row: Line = serde_json::from_slice(line).ok()?;
    let payload = row.payload.map_or("null", RawValue::get);
    let payload = serde_json::from_str(payload).unwrap_or_default();
    Some((row, payload))
}

/// The rollout at `path`, looked over up to the byte `until`, and its calls at
/// the byte `kept`. `tools`: those before it.
fn look_over(
    path: &Path,
    tools: Tools,
    kept: u64,
    until: u64,
) -> std::io::Result<(CodexFile, Tools)> {
    let mut file = CodexFile {
        tools,
        ..CodexFile::new(true)
    };
    let mut known = None;
    let len = std::fs::metadata(path)?.len().min(until);
    for_each_line(path, 0, len, |line, end| {
        if end > kept && known.is_none() {
            known = Some(file.tools.clone());
        }
        file.look_over(line, end);
        true
    })?;
    file.looked_over();
    file.is_cut = file.seen < len;
    let known = known.unwrap_or_else(|| file.tools.clone());
    Ok((file, known))
}

/// The same from the byte `from` on, where a turn begins.
fn look_over_from(path: &Path, from: u64) -> std::io::Result<CodexFile> {
    let mut file = CodexFile::of_last_turns();
    let len = std::fs::metadata(path)?.len();
    for_each_line(path, from, len, |line, end| {
        file.look_over(line, end);
        !file.lacks_before
    })?;
    file.looked_over();
    file.is_cut = file.seen < len;
    Ok(file)
}

/// Where the line begins with which the turn begins that ends with `tip`, looked
/// for from the end of the rollout at `path`. Of no other than the last that
/// ends so, and not in one that is compressed.
fn turn_of(path: &Path, tip: u64) -> std::io::Result<Option<u64>> {
    if path.extension().is_some_and(|ext| ext == "zst") {
        return Ok(None);
    }
    let mut file = std::fs::File::open(path)?;
    let mut turn = None;
    let mut found = None;
    for_each_line_back(&mut file, |line, at| {
        let Some((_, payload)) = parse(line) else {
            return true;
        };
        let id = payload.turn_id.as_deref().unwrap_or_default();
        match payload.kind.as_deref().unwrap_or_default() {
            "task_complete" | "turn_complete" | "turn_aborted" if turn.is_none() => {
                let is_it = !id.is_empty() && record_id(&turn_end(id)) == tip;
                turn = is_it.then(|| id.to_owned());
            }
            "task_started" | "turn_started" if turn.is_some() => {
                found = turn.take_if(|turn| turn == id).map(|_| at);
                return false;
            }
            _ => {}
        }
        true
    })?;
    Ok(found)
}

/// Each line of `file` that may begin or end a turn, and where it begins, the
/// last one first, until `each` has enough.
fn for_each_line_back(
    file: &mut std::fs::File,
    mut each: impl FnMut(&[u8], u64) -> bool,
) -> std::io::Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    /// Its kind is in the first so many bytes of a row.
    const HEAD: u64 = 400;
    const CHUNK: u64 = 1 << 18;
    let mut at = file.metadata()?.len();
    let mut read = |from: u64, to: u64| {
        let mut bytes = vec![0; usize::try_from(to - from).unwrap_or_default()];
        file.seek(SeekFrom::Start(from))?;
        file.read_exact(&mut bytes).map(|()| bytes)
    };
    let is_about_turns = |head: &[u8]| {
        let names = ["_complete\"", "turn_aborted\"", "_started\""];
        names
            .iter()
            .any(|name| memchr::memmem::find(head, name.as_bytes()).is_some())
    };
    // Where the line ends whose beginning is looked for. One without a line
    // break at its end is not written yet.
    let mut end = None;
    while at > 0 {
        let from = at.saturating_sub(CHUNK);
        let chunk = read(from, at)?;
        let breaks = memchr::memrchr_iter(b'\n', &chunk).map(|nth| from + nth as u64 + 1);
        for begin in breaks.chain((from == 0).then_some(0)) {
            let Some(end) = end.replace(begin).filter(|end| *end > begin) else {
                continue;
            };
            let head = read(begin, end.min(begin + HEAD))?;
            if is_about_turns(&head) && !each(&read(begin, end)?, begin) {
                return Ok(());
            }
        }
        at = from;
    }
    Ok(())
}

pub(super) fn time_in(at: &str) -> Option<time::OffsetDateTime> {
    let format = &time::format_description::well_known::Rfc3339;
    time::OffsetDateTime::parse(at, format).ok()
}

/// Whether anything is said in the rollout at `path` (blocking).
pub fn codex_says_anything(path: &Path) -> std::io::Result<bool> {
    let mut says = Opening::read(path)?.base.is_some();
    let (mut file, _) = look_over(path, Tools::default(), u64::MAX, u64::MAX)?;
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
    let opening = Opening::read(path)?;
    let (chain, problem) = Rollouts::default().chain(path, opening.base.as_ref());
    if let Some(problem) = problem {
        return Err(std::io::Error::other(problem));
    }
    let mut found = CodexTurns::default();
    for (path, kept) in chain {
        let (file, _) = look_over(&path, Tools::default(), kept, kept)?;
        let part = Part::new(&path, file, kept);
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
pub fn codex_row_items(row: &str) -> Vec<ConversationItem> {
    let Ok(row) = serde_json::from_str::<Value>(row) else {
        return Vec::new();
    };
    let payload = &row["payload"];
    let said = || words(payload, String::new(), None);
    let item = match (row["type"].as_str(), payload["type"].as_str()) {
        (Some("response_item"), Some(kind)) if kind.contains("_call") => tool(payload, None),
        (Some("response_item"), Some(_)) | (Some("event_msg"), Some("user_message")) => said(),
        (Some("event_msg"), Some("item_completed")) => match as_sent(&payload["item"]) {
            Some(item) => {
                let of = [STARTED, ENDED].map(|method| shown(method, &item, None));
                return of.into_iter().flatten().collect();
            }
            None => said(),
        },
        _ => None,
    };
    item.into_iter().collect()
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
            error: None,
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
            error: None,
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

/// A user-role item Codex wrote itself (the folder, the date, AGENTS.md, a
/// skill, a subagent's end): sent to the model, never typed by anyone.
pub fn injected_context(text: &str) -> bool {
    [
        "<environment_context",
        "<user_instructions",
        "# AGENTS.md instructions for",
    ]
    .iter()
    .any(|start| text.trim_start().starts_with(start))
        // One the user typed goes on after it.
        || is_only_tags(text, &["turn_aborted", "skill", "subagent_notification"])
}

mod tools;

#[cfg(test)]
pub(super) mod tests;
