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
use std::rc::Rc;

use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::Value;
use workspacer_kernel::user_request::is_only_tags;

use super::file::{for_each_line, record_id, FileReader, Record, TakenBack};
use super::import::{PART_BYTES, PART_ITEMS};
use super::turns::{Turn, Turns};
use super::ConversationItem;
use crate::providers::codex::{async_questions, proposed_plan};
use crate::providers::codex_rollout::{not_unpacked, rollout_by_id, rollouts_of_thread};
use tools::{as_sent, shown, tool, Tools, ENDED, STARTED, TOOLS};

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
    /// yet.
    Item(bool),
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
    /// How far it was read.
    at: u64,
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
    /// Turns dropped again, from the end of their first line up to that of
    /// the record that dropped them. A later one ends later too.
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
                match self.tools.call(id, name, namespace, &arguments) {
                    true => Says::Tool.into(),
                    false => Step::default(),
                }
            }
            ("response_item", "function_call_output" | "custom_tool_call_output") => {
                let call = payload.call_id.as_deref().unwrap_or_default();
                let output = payload.output.map_or("null", RawValue::get);
                match self.tools.output(call, output) {
                    Ok(Some(item)) => Says::Went(vec![item]).into(),
                    Ok(None) => Says::Tool.into(),
                    Err(()) => Step::default(),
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
                    self.tools.has_items = false;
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
                        self.tools.has_items = true;
                        self.user(item.client_id, item.id, end).into()
                    }
                    Some("AgentMessage" | "Plan") => self.words(item.id).into(),
                    Some(kind) if TOOLS.contains(&kind) => {
                        Says::Item(self.tools.item(item.id.as_deref().unwrap_or_default())).into()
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
        }
        let unnamed = client_id.is_none();
        let (uuid, _) = self.name(client_id.or(id));
        self.sent.push(Sent {
            turn: self.turn.clone(),
            from: self.turn_from,
            back: TakenBack {
                uuid: uuid.clone(),
                at: None,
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
        let gone = self.gone.partition_point(|(from, _)| *from < first.from);
        self.gone.truncate(gone);
        self.gone.push((first.from, end));
        let turns = self.turns.partition_point(|(_, from)| *from < first.from);
        self.turns.truncate(turns);
        Some(first.back)
    }

    /// What the thread left behind as it went on in this file, which begins
    /// with `line` and builds on `parts`: of the conversation as each of its
    /// earlier files has it, the first message that is not in this one. The
    /// chat is as far as one of them, and the part this one builds on can be
    /// another thread's, which this one was forked from.
    fn left_behind(&self, line: &[u8], parts: &[Part]) -> Vec<TakenBack> {
        let kept = parts.iter().flat_map(|part| {
            let sent = part.file.sent.iter();
            sent.take_while(|sent| sent.from <= part.kept)
        });
        let kept: HashSet<&str> = kept.map(|sent| sent.back.uuid.as_str()).collect();
        let mut left: Vec<TakenBack> = Vec::new();
        let mut known = Outlines::default();
        for path in rollouts_of_thread(&self.thread) {
            let mut is_this = false;
            let read = for_each_line(&path, 0, u64::MAX, |first, _| {
                is_this = first.trim_ascii_end() == line.trim_ascii_end();
                false
            });
            if is_this {
                break;
            }
            let Some(before) = read.ok().and_then(|_| Outline::read(&path)) else {
                continue;
            };
            let first = known.first(Rc::new(before), |uuid| !kept.contains(uuid));
            left.extend(first.filter(|first| !left.contains(first)));
        }
        left
    }

    /// The rollouts this one builds on, the oldest first. One that is gone is
    /// left out with those before it. One that is there and cannot be read is
    /// an error, as it may be read another time.
    fn parts(&self, base: Base) -> std::io::Result<Vec<Part>> {
        let mut parts: Vec<Part> = Vec::new();
        let mut next = Some(base);
        while let Some(base) = next.take() {
            let path = rollout_by_id(&base.thread_id);
            let unread = path.is_none().then(|| not_unpacked(&base.thread_id));
            if let Some(why) = unread.flatten() {
                let why = format!("the conversation it was forked from: {why}");
                return Err(std::io::Error::other(why));
            }
            let Some(path) = path.filter(|path| parts.iter().all(|part| part.path != *path)) else {
                tracing::warn!(rollout = %base.thread_id, "the start of a Codex conversation is not there");
                break;
            };
            let (file, before) = look_over(&path)?;
            next = before;
            parts.push(Part {
                path,
                file,
                kept: base.end_byte_offset,
                at: 0,
            });
        }
        parts.reverse();
        Ok(parts)
    }
}

/// What a rollout has of the user's, and builds on.
struct Outline {
    sent: Vec<Sent>,
    base: Option<Base>,
}

impl Outline {
    fn read(path: &Path) -> Option<Self> {
        let (file, base) = look_over(path).ok()?;
        Some(Self {
            sent: file.sent,
            base,
        })
    }
}

/// The ones read so far, by the ids they are named by.
#[derive(Default)]
struct Outlines(HashMap<String, Option<Rc<Outline>>>);

impl Outlines {
    /// The first message, of the conversation that ends with `last`, that
    /// `is_it`.
    fn first(&mut self, last: Rc<Outline>, is_it: impl Fn(&str) -> bool) -> Option<TakenBack> {
        let (mut first, mut named) = (None, HashSet::new());
        let (mut next, mut kept) = (Some(last), u64::MAX);
        while let Some(part) = next.take() {
            let mut sent = part.sent.iter().take_while(|sent| sent.from <= kept);
            first = sent
                .find(|sent| is_it(&sent.back.uuid))
                .map(|sent| sent.back.clone())
                .or(first);
            let Some(base) = part
                .base
                .as_ref()
                .filter(|base| named.insert(base.thread_id.clone()))
            else {
                break;
            };
            kept = base.end_byte_offset;
            let known = self.0.entry(base.thread_id.clone());
            let read = || Some(Rc::new(Outline::read(&rollout_by_id(&base.thread_id)?)?));
            next = known.or_insert_with(read).clone();
        }
        first
    }
}

/// What is said in it, a part at a time.
impl Iterator for Part {
    type Item = std::io::Result<Vec<Record>>;

    fn next(&mut self) -> Option<Self::Item> {
        let (from, mut records, mut items) = (self.at, Vec::new(), 0);
        let read = for_each_line(&self.path, from, self.kept, |line, end| {
            let record = self.file.read(line, end);
            items += record.items.len();
            if record.id.is_some() || !record.items.is_empty() {
                records.push(record);
            }
            items < PART_ITEMS && end < from + PART_BYTES
        });
        match read {
            Ok(end) => self.at = end,
            Err(err) => return Some(Err(err)),
        }
        (self.at > from).then_some(Ok(records))
    }
}

impl Part {
    /// Where what comes after the end `tip` of a turn begins, if it is here.
    fn after(&self, tip: u64) -> Option<u64> {
        let ends = self.file.steps.iter();
        let ends = ends.filter(|(end, step)| step.id == Some(tip) && **end <= self.kept);
        let Some(end) = ends.map(|(end, _)| *end).max() else {
            return self.after_unended(tip);
        };
        // That turn was dropped: what goes on does so behind the record of it.
        let mut gone = self.file.gone.iter();
        let gone = gone.find(|(from, to)| (*from..*to).contains(&end));
        Some(gone.map_or(end, |(_, to)| *to))
    }

    /// The same for a turn that a driver heard end, while Codex was killed
    /// before it wrote so.
    fn after_unended(&self, tip: u64) -> Option<u64> {
        let turns = self.file.turns.iter();
        let mut turns = turns.take_while(|(_, from)| *from <= self.kept);
        turns.find(|(turn, _)| record_id(&turn_end(turn)) == tip)?;
        Some(turns.next().map_or(self.kept, |(_, from)| *from))
    }

    /// Read on up to where `turn` ends, or the next one begins. `false` when
    /// that was the end of this.
    fn read_turn(&mut self, turn: &mut Turn) -> std::io::Result<bool> {
        let (file, from) = (&mut self.file, self.at);
        self.at = for_each_line(&self.path, from, self.kept, |line, end| {
            let record = file.read(line, end);
            let items = record.items.into_iter();
            turn.items.extend(items.map(|item| (item, record.unnamed)));
            turn.took_back.extend(record.took_back);
            turn.over = record.id;
            let begins = file.turns.binary_search_by_key(&end, |(_, from)| *from);
            turn.over.is_none() && (begins.is_err() || turn.items.is_empty())
        })?;
        Ok((from + 1..self.kept).contains(&self.at))
    }
}

/// The turns of a conversation from one on.
struct TurnsAfter {
    /// What the thread left behind before them.
    took_back: Vec<TakenBack>,
    /// The rollouts they are in. The last is the conversation's own.
    parts: VecDeque<Part>,
    end: u64,
}

impl Turns for TurnsAfter {
    fn next(&mut self) -> std::io::Result<Option<Turn>> {
        let mut turn = Turn {
            took_back: std::mem::take(&mut self.took_back),
            ..Turn::default()
        };
        loop {
            let last = self.parts.len() == 1;
            let Some(part) = self.parts.front_mut() else {
                return Ok((!turn.is_nothing()).then_some(turn));
            };
            let goes_on = part.read_turn(&mut turn)?;
            if last {
                self.end = part.at;
                turn.end = Some(self.end);
            }
            if !goes_on {
                self.parts.pop_front();
            }
            if !turn.is_nothing() {
                return Ok(Some(turn));
            }
        }
    }

    fn end(&self) -> u64 {
        self.end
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

    fn turns_after(
        &self,
        path: &Path,
        tip: Option<u64>,
    ) -> std::io::Result<Option<Box<dyn Turns>>> {
        // Of a subagent's chat no driver hears.
        if self.alone {
            return Ok(None);
        }
        let (file, base) = look_over(path)?;
        let (kept, says_turns) = (file.seen, file.says_turns);
        let mut own = Part {
            path: path.to_owned(),
            file,
            kept,
            at: 0,
        };
        let (mut parts, mut took_back) = (Vec::new(), Vec::new());
        if let Some(from) = tip.and_then(|tip| own.after(tip)) {
            own.at = from;
        } else {
            if let Some(base) = base {
                parts = own.file.parts(base)?;
            }
            for_each_line(path, 0, kept, |line, _| {
                took_back = own.file.left_behind(line, &parts);
                false
            })?;
            if let Some(tip) = tip {
                let found = parts.iter().enumerate().rev();
                let found = found.filter_map(|(nth, part)| Some((nth, part.after(tip)?)));
                let Some((nth, from)) = found.take(1).next() else {
                    return Ok(None);
                };
                parts.drain(..nth);
                parts[0].at = from;
            } else if !says_turns {
                return Ok(None);
            }
        }
        parts.push(own);
        Ok(Some(Box::new(TurnsAfter {
            took_back,
            end: 0,
            parts: parts.into(),
        })))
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
        let gone = self.gone.partition_point(|(from, _)| *from <= end);
        let gone = self.gone[..gone].last().is_some_and(|(_, to)| end < *to);
        let Some(says) = step.says.filter(|_| !gone) else {
            return record;
        };
        if let Says::Began(base) = says {
            let parts = match base.map(|base| self.parts(base)).transpose() {
                Ok(parts) => parts.unwrap_or_default(),
                Err(err) => {
                    record.rest = Some(Box::new(std::iter::once(Err(err))));
                    return record;
                }
            };
            record.took_back = self.left_behind(line, &parts);
            if !parts.is_empty() {
                record.rest = Some(Box::new(parts.into_iter().flatten()));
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
            Says::Tool => tool(&row["payload"], at),
            Says::Went(items) => {
                let items = items.iter().flat_map(|item| shown(ENDED, item, at.clone()));
                record.items.extend(items);
                None
            }
            Says::Item(begins) => {
                let item = as_sent(&row["payload"]["item"]).unwrap_or_default();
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
    let parts = base.map(|base| file.parts(base)).transpose()?;
    let mut parts = parts.unwrap_or_default();
    parts.push(Part {
        path: path.to_owned(),
        kept: file.seen,
        at: 0,
        file,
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
