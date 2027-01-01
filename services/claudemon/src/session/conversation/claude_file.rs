//! Claude Code's transcript as a chat's file (see [`super::file`]).
//!
//! The transcript is a tree written in the order things happened: every row
//! names the one it follows (`parentUuid`). Going back to an earlier message
//! deletes nothing. The next message simply follows the row before that one,
//! and the rows taken back stay in the file. Nothing marks them, so this
//! finds them: two of the user's messages that follow the same row cannot
//! both be in the chat, unless both go on (the conversation was open twice).
//! One that follows none begins a tree of its own and takes nothing back: in
//! some files no row names another, and better too much is shown than too
//! little.
//! Everything else is in the chat in file order, also where the tree has more
//! than one branch: calls made in parallel do that. A compaction starts a tree
//! of its own and names the row it came after.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::Value;

use super::file::{record_id, FileReader, Record, TakenBack};
use super::rows::{ApiErrorMarking, RowReader};

/// What of a row says where it belongs. The rest of it, which can be
/// megabytes, is not even decoded.
#[derive(Deserialize)]
struct Place<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    uuid: Option<Cow<'a, str>>,
    /// `Some(None)` is the first row of a tree. A row that says nothing of
    /// its parent is of no known place.
    #[serde(rename = "parentUuid", default, deserialize_with = "said")]
    parent: Option<Option<String>>,
    /// The row a compaction came after, which begins a tree of its own.
    #[serde(rename = "logicalParentUuid", default)]
    after: Option<String>,
    #[serde(borrow, default)]
    subtype: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(rename = "isMeta", default)]
    meta: Option<bool>,
    #[serde(rename = "isSidechain", default)]
    sidechain: Option<bool>,
    #[serde(rename = "isCompactSummary", default)]
    summary: Option<bool>,
    #[serde(borrow, default)]
    message: Option<Message<'a>>,
}

fn said<'de, D: serde::Deserializer<'de>>(value: D) -> Result<Option<Option<String>>, D::Error> {
    Option::deserialize(value).map(Some)
}

#[derive(Deserialize)]
struct Message<'a> {
    #[serde(borrow, default)]
    content: Option<&'a RawValue>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The user's: a message or a command.
    Said,
    /// What a message can follow: a reply, a tool's result, a compaction, a
    /// row of no known place.
    Base,
    /// Neither (a duration, an attachment): passed over.
    Between,
}

/// No row: before the first one, or in no file.
const NONE: u32 = u32::MAX;

struct Row {
    parent: u32,
    /// The last row that follows this one, and the one before it that follows
    /// the same row.
    child: u32,
    sibling: u32,
    /// The [`Kind::Base`] it follows, or else the first row of its tree,
    /// whatever is between.
    base: u32,
    /// The user's message it follows with nothing but [`Kind::Between`] between
    /// them, or the nearest one further up that was not taken back.
    message: u32,
    kind: Kind,
    taken_back: bool,
    /// [`Self::taken_back`], and the chat was told of it.
    told: bool,
    /// Its id, and for a command its time too, as [`TakenBack::with`] has them.
    id: u64,
    command: Option<u64>,
    /// Where its line ends: a later line with the same uuid repeats it.
    end: u64,
}

impl Row {
    /// A message of the user's that follows another row.
    fn is_answer(&self) -> bool {
        self.kind == Kind::Said && self.base != NONE
    }
}

/// A message of the user's.
struct Said {
    row: u32,
    back: TakenBack,
}

/// The user's messages that follow one row, in file order.
#[derive(Default)]
struct Messages {
    there: Vec<Said>,
    /// Each one of `there` follows the one before it.
    in_a_row: bool,
    /// Those the file as it was looked over takes back, with the last row of
    /// each one's own branch: the first message after that took it back. The
    /// one with the earliest is last.
    gone: Vec<(u32, Said)>,
}

pub struct ClaudeFile {
    /// A subagent's own transcript: its rows are all marked as a sidechain.
    child: bool,
    marking: ApiErrorMarking,
    rows: Vec<Row>,
    index: HashMap<u64, u32>,
    /// By the row they follow. There can be thousands after one: nothing here
    /// may go through them for each.
    said: HashMap<u32, Messages>,
    reader: RowReader,
}

impl ClaudeFile {
    pub fn new(child: bool, marking: ApiErrorMarking) -> Self {
        Self {
            child,
            marking,
            rows: Vec::new(),
            index: HashMap::new(),
            said: HashMap::new(),
            reader: RowReader::default(),
        }
    }

    fn parse<'a>(&self, line: &'a [u8]) -> Option<Place<'a>> {
        let row: Place<'a> = serde_json::from_slice(line).ok()?;
        (row.sidechain != Some(true) || self.child).then_some(row)
    }

    /// Put the row into the tree.
    fn add(&mut self, row: &Place<'_>, end: u64) -> Option<u32> {
        let uuid = row.uuid.as_deref()?;
        let id = record_id(uuid);
        if let Some(known) = self.index.get(&id) {
            return Some(*known);
        }
        let ix = u32::try_from(self.rows.len())
            .ok()
            .filter(|ix| *ix < NONE)?;
        let parent = match &row.parent {
            Some(None) => {
                let after = row.after.as_ref();
                let after = after.and_then(|after| self.index.get(&record_id(after)));
                Some(after.copied().unwrap_or(NONE))
            }
            // One of another file, or that was never written: where this row
            // belongs is not known.
            Some(Some(parent)) => self.index.get(&record_id(parent)).copied(),
            None => None,
        };
        let kind = match parent {
            Some(_) => kind_of(row),
            None => Kind::Base,
        };
        self.index.insert(id, ix);
        let parent = parent.unwrap_or(NONE);
        let mut new = Row {
            parent,
            child: NONE,
            sibling: NONE,
            base: NONE,
            message: NONE,
            kind,
            taken_back: false,
            told: false,
            id,
            command: None,
            end,
        };
        if parent != NONE {
            let before = self.there_from(parent);
            let parent_row = &mut self.rows[parent as usize];
            new.taken_back = parent_row.taken_back;
            new.sibling = std::mem::replace(&mut parent_row.child, ix);
            (new.base, new.message) = match parent_row {
                Row { base: NONE, .. } => (parent, NONE),
                Row { kind, .. } if *kind == Kind::Base => (parent, NONE),
                Row { base, .. } => (*base, before),
            };
        }
        if new.is_answer() {
            let content = row.message.as_ref().and_then(|message| message.content);
            let command = content.is_some_and(|content| content.get().contains("<command-name"));
            let at = row.timestamp.as_deref().filter(|_| command);
            new.command = at.map(record_id);
            self.said.entry(new.base).or_default().there.push(Said {
                row: ix,
                back: TakenBack {
                    uuid: uuid.to_owned(),
                    at: at.map(str::to_owned),
                    with: None,
                },
            });
        }
        self.rows.push(new);
        Some(ix)
    }

    /// The message at `row`, or the nearest one it follows, that was not taken
    /// back.
    fn there_from(&mut self, row: u32) -> u32 {
        let mut at = row;
        while at != NONE {
            let Row { kind, message, .. } = self.rows[at as usize];
            let gone = |rows: &[Row], at: u32| at != NONE && rows[at as usize].taken_back;
            if kind == Kind::Said && !gone(&self.rows, at) {
                break;
            }
            // So that the next one has a shorter way.
            if gone(&self.rows, message) {
                self.rows[at as usize].message = self.rows[message as usize].message;
            }
            at = message;
        }
        at
    }

    /// The last row of each one's own branch, among the first `rows`.
    fn ends_of_branches(&self, rows: usize) -> Vec<u32> {
        let mut last: Vec<u32> = (0..rows as u32).collect();
        for ix in (0..rows).rev() {
            let parent = self.rows[ix].parent;
            if parent != NONE {
                last[parent as usize] = last[parent as usize].max(last[ix]);
            }
        }
        last
    }

    /// `row` was taken back, with what followed it so far.
    fn take_back(&mut self, row: u32) {
        let mut branch = vec![row];
        while let Some(at) = branch.pop() {
            let row = &mut self.rows[at as usize];
            // What follows it is gone too, then.
            if std::mem::replace(&mut row.taken_back, true) {
                continue;
            }
            let mut child = row.child;
            while child != NONE {
                branch.push(child);
                child = self.rows[child as usize].sibling;
            }
        }
    }

    /// The messages `back`, with all that is to go from the chat with them. What
    /// went before is not named again.
    fn told(&mut self, back: Vec<Said>) -> Vec<TakenBack> {
        let mut with = HashSet::new();
        let mut branch: Vec<u32> = back.iter().map(|said| said.row).collect();
        while let Some(at) = branch.pop() {
            let row = &mut self.rows[at as usize];
            if std::mem::replace(&mut row.told, true) {
                continue;
            }
            with.insert(row.id);
            with.extend(row.command);
            let mut child = row.child;
            while child != NONE {
                branch.push(child);
                child = self.rows[child as usize].sibling;
            }
        }
        let with = Arc::new(with);
        let back = back.into_iter().map(|said| TakenBack {
            with: Some(with.clone()),
            ..said.back
        });
        back.collect()
    }

    /// The messages that the one at `by`, written just now, takes back: all
    /// that follow the same row, but those it comes after itself. Nothing can
    /// have gone on after it.
    fn takes_back(&mut self, by: u32) -> Vec<TakenBack> {
        let row = &self.rows[by as usize];
        let messages = row.is_answer().then(|| self.said.get_mut(&row.base));
        let Some(messages) = messages.flatten() else {
            return Vec::new();
        };
        let itself = messages.there.pop();
        let mut before = self.rows[by as usize].message;
        let (mut kept, mut back) = (Vec::new(), Vec::new());
        while let Some(said) = messages.there.pop() {
            let row = &self.rows[said.row as usize];
            if said.row == before {
                before = row.message;
                kept.push(said);
                if messages.in_a_row {
                    break;
                }
            } else if !row.taken_back {
                back.push(said);
            }
        }
        messages.there.extend(kept.into_iter().rev().chain(itself));
        messages.in_a_row = true;
        back.reverse();
        back.iter().for_each(|said| self.take_back(said.row));
        self.told(back)
    }

    /// The same of one that was looked over. Each is told of once: the chat
    /// has gone back to before it then.
    fn took_back(&mut self, by: u32) -> Vec<TakenBack> {
        let row = &self.rows[by as usize];
        let messages = row.is_answer().then(|| self.said.get_mut(&row.base));
        let Some(Messages { gone, .. }) = messages.flatten() else {
            return Vec::new();
        };
        let first = gone.partition_point(|(last, _)| *last > by);
        let mut back: Vec<Said> = gone.drain(first..).map(|(_, said)| said).collect();
        back.sort_unstable_by_key(|said| said.row);
        self.told(back)
    }
}

fn kind_of(row: &Place<'_>) -> Kind {
    match row.kind.as_deref() {
        Some("assistant") => Kind::Base,
        Some("system") if row.subtype.as_deref() == Some("compact_boundary") => Kind::Base,
        Some("user") if row.summary == Some(true) => Kind::Base,
        Some("user") if row.meta == Some(true) => Kind::Between,
        Some("user") => {
            let content = row.message.as_ref().and_then(|message| message.content);
            let start = content.map_or("", |content| content.get());
            let start = &start[..start.floor_char_boundary(400)];
            // What the CLI wrote itself.
            if start.contains("\"tool_result\"")
                || start.contains("\"tool_use_id\"")
                || start.starts_with("\"<task-notification>")
                || start.contains("\"text\":\"<task-notification>")
            {
                Kind::Base
            } else {
                Kind::Said
            }
        }
        _ => Kind::Between,
    }
}

impl FileReader for ClaudeFile {
    fn look_over(&mut self, line: &[u8], end: u64) -> Option<u64> {
        let row = self.parse(line)?;
        self.add(&row, end)?;
        row.uuid.as_deref().map(record_id)
    }

    fn looked_over(&mut self) {
        let last = self.ends_of_branches(self.rows.len());
        let mut back = Vec::new();
        for messages in self.said.values_mut() {
            let newest = messages.there.last().map_or(0, |said| said.row);
            let there = std::mem::take(&mut messages.there).into_iter();
            let (gone, there): (Vec<_>, Vec<_>) = there
                .map(|said| (last[said.row as usize], said))
                .partition(|(last, _)| *last < newest);
            messages.there = there.into_iter().map(|(_, said)| said).collect();
            messages.gone = gone;
            messages
                .gone
                .sort_unstable_by_key(|(last, _)| std::cmp::Reverse(*last));
            back.extend(messages.gone.iter().map(|(_, said)| said.row));
        }
        back.into_iter().for_each(|row| self.take_back(row));
    }

    fn came_back(&self, from: u64) -> HashSet<u64> {
        let known = self.rows.partition_point(|row| row.end <= from);
        let (then, now) = (
            self.ends_of_branches(known),
            self.ends_of_branches(self.rows.len()),
        );
        let said = (0..known).filter(|ix| self.rows[*ix].is_answer());
        let newest: HashMap<u32, u32> = said.map(|ix| (self.rows[ix].base, ix as u32)).collect();
        let mut back = HashSet::new();
        let mut is_back = vec![false; known];
        for (ix, row) in self.rows[..known].iter().enumerate() {
            // A message that had been taken back by then, and went on since.
            let itself = row.is_answer() && then[ix] < newest[&row.base] && now[ix] >= known as u32;
            if itself || row.parent != NONE && is_back[row.parent as usize] {
                is_back[ix] = true;
                back.insert(row.end);
            }
        }
        back
    }

    fn read(&mut self, line: &[u8], end: u64) -> Record {
        let mut record = Record::default();
        if let Some(row) = self.parse(line) {
            let known = self.rows.len();
            if let Some(ix) = self.add(&row, end) {
                record.id = row.uuid.as_deref().map(record_id);
                let at = &self.rows[ix as usize];
                if (ix as usize) < known {
                    if at.taken_back || at.end != end {
                        return record;
                    }
                    record.took_back = self.took_back(ix);
                } else {
                    record.brings_back = at.taken_back;
                    record.took_back = self.takes_back(ix);
                }
            }
        }
        let Ok(mut value) = serde_json::from_slice::<Value>(line) else {
            return record;
        };
        if self.child && value.is_object() {
            // In the child's own transcript these rows are its main timeline.
            value["isSidechain"] = Value::Bool(false);
        }
        record.items = self.reader.items(&value, self.marking);
        record
    }
}

/// `files` of one session, the one in which something was said last at the end
/// (blocking, a small read of each). Where no time says so they stay as they
/// are.
pub fn by_last_words(files: &mut [PathBuf]) {
    if files.len() > 1 {
        files.sort_by_cached_key(|path| last_said(path).unwrap_or_default());
    }
}

/// The transcripts of one session in the order in which things were said in
/// them (blocking, reads them all). One that was left and gone back to comes
/// more than once, each time but the last with the byte to read it up to.
pub(super) fn in_turns(files: &[PathBuf]) -> Vec<(PathBuf, Option<u64>)> {
    let (mut sent, mut known) = (Vec::new(), HashSet::new());
    for (ix, path) in files.iter().enumerate().filter(|_| files.len() > 1) {
        let (mut from, mut latest) = (0, String::new());
        // One that cannot be read says so as it is imported.
        let _ = super::file::for_each_line(path, 0, u64::MAX, |line, end| {
            let begins = std::mem::replace(&mut from, end);
            let Ok(row) = serde_json::from_slice::<Place>(line) else {
                return true;
            };
            let itself = row.meta != Some(true) && row.sidechain != Some(true);
            let content = row.message.as_ref().and_then(|message| message.content);
            let answers = |content: &RawValue| content.get().contains(r#""type":"tool_result""#);
            if row.kind.as_deref() != Some("user") || !itself || content.is_some_and(answers) {
                return true;
            }
            if let (Some(uuid), Some(at)) = (row.uuid, row.timestamp) {
                // What a resume copied into another was said before.
                if known.insert(record_id(&uuid)) {
                    latest = latest.as_str().max(&*at).to_owned();
                    sent.push((latest.clone(), ix, begins));
                }
            }
            true
        });
    }
    sent.sort_by(|a, b| a.0.cmp(&b.0));
    let mut parts: Vec<(usize, Option<u64>)> = Vec::new();
    for (_, ix, begins) in sent {
        if parts.last().is_some_and(|last| last.0 == ix) {
            continue;
        }
        if let Some(before) = parts.iter_mut().rfind(|part| part.0 == ix) {
            before.1 = Some(begins);
        }
        parts.push((ix, None));
    }
    let silent = (0..files.len()).filter(|ix| parts.iter().all(|part| part.0 != *ix));
    let mut all: Vec<_> = silent.map(|ix| (ix, None)).collect();
    all.append(&mut parts);
    let named = |(ix, until): (usize, _)| (files[ix].clone(), until);
    all.into_iter().map(named).collect()
}

/// When the user or Claude last said something in the transcript at `path`.
fn last_said(path: &std::path::Path) -> std::io::Result<Option<String>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let mut tail = 1 << 16;
    loop {
        let from = len.saturating_sub(tail);
        file.seek(SeekFrom::Start(from))?;
        let mut rows = Vec::new();
        (&file).take(len - from).read_to_end(&mut rows)?;
        // The first may have begun before, and is no row then.
        let at = rows.rsplit(|byte| *byte == b'\n').find_map(|row| {
            let row: Place = serde_json::from_slice(row).ok()?;
            let says = matches!(row.kind.as_deref(), Some("user" | "assistant"));
            let itself = row.meta != Some(true) && row.sidechain != Some(true);
            row.timestamp
                .filter(|_| says && itself)
                .map(Cow::into_owned)
        });
        if at.is_some() || from == 0 {
            return Ok(at);
        }
        tail *= 16;
    }
}

/// When the conversation in the transcript at `path` began, if with a `/clear`
/// and something was said in it (blocking).
pub fn began_with_clear(path: &std::path::Path) -> Option<time::OffsetDateTime> {
    use time::format_description::well_known::Rfc3339;
    let (mut began, mut says) = (None, false);
    let read = super::file::for_each_line(path, 0, FIRST_ROWS, |line, _| {
        let Ok(row) = serde_json::from_slice::<Place>(line) else {
            return true;
        };
        let content = row.message.as_ref().and_then(|message| message.content);
        let content = content.map_or("", |content| content.get());
        match row.kind.as_deref() {
            Some("user") if content.contains("<command-name>/clear</command-name>") => {
                let at = row.timestamp.as_deref();
                began = at.and_then(|at| time::OffsetDateTime::parse(at, &Rfc3339).ok());
            }
            Some("user") if row.meta != Some(true) => return began.is_some(),
            Some("assistant") => says = true,
            _ => {}
        }
        !says
    });
    began.filter(|_| says && read.is_ok())
}

/// How much of a file [`began_with_clear`] reads at most.
const FIRST_ROWS: u64 = 1 << 20;

/// Whether there is anything to show in the transcript at `path` (blocking).
pub fn claude_says_anything(path: &std::path::Path) -> std::io::Result<bool> {
    let mut file = ClaudeFile::new(false, ApiErrorMarking::Tailer);
    let len = std::fs::metadata(path)?.len();
    let mut says = false;
    super::file::for_each_line(path, 0, len, |line, end| {
        says = !file.read(line, end).items.is_empty();
        !says
    })?;
    Ok(says)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::session::conversation::ConversationItem;

    /// Rows as the CLI (2.1.358) writes them, one after the other.
    pub(super) fn user(uuid: &str, parent: Option<&str>, text: &str) -> Value {
        json!({"type": "user", "uuid": uuid, "parentUuid": parent, "isSidechain": false,
            "timestamp": "2026-01-01T00:00:00.000Z",
            "message": {"role": "user", "content": text}})
    }

    fn reply(uuid: &str, parent: &str, text: &str) -> Value {
        json!({"type": "assistant", "uuid": uuid, "parentUuid": parent, "isSidechain": false,
            "timestamp": "2026-01-01T00:00:01.000Z",
            "message": {"id": format!("msg_{uuid}"), "role": "assistant",
                "content": [{"type": "text", "text": text}]}})
    }

    fn between(uuid: &str, parent: Option<&str>) -> Value {
        json!({"type": "system", "subtype": "turn_duration", "uuid": uuid, "parentUuid": parent})
    }

    fn texts(record: &Record) -> Vec<String> {
        let text = |item: &ConversationItem| match item {
            ConversationItem::UserMessage { text, .. }
            | ConversationItem::AssistantText { text, .. } => text.clone(),
            other => format!("{other:?}"),
        };
        record.items.iter().map(text).collect()
    }

    fn lines(rows: &[Value]) -> Vec<(Vec<u8>, u64)> {
        let mut end = 0;
        rows.iter()
            .map(|row| {
                let line = format!("{row}\n").into_bytes();
                end += line.len() as u64;
                (line, end)
            })
            .collect()
    }

    /// What is in the chat of a file that is there whole.
    fn whole(rows: &[Value]) -> Vec<String> {
        let mut file = ClaudeFile::new(false, ApiErrorMarking::Tailer);
        let lines = lines(rows);
        for (line, end) in &lines {
            file.look_over(line, *end);
        }
        file.looked_over();
        lines
            .iter()
            .flat_map(|(line, end)| texts(&file.read(line, *end)))
            .collect()
    }

    fn rewound() -> Vec<Value> {
        vec![
            user("u1", None, "one"),
            reply("a1", "u1", "first"),
            between("d1", Some("a1")),
            user("u2", Some("d1"), "two"),
            reply("a2", "u2", "second"),
            between("d2", Some("a2")),
            user("u3", Some("d2"), "three"),
            user("u4", Some("d1"), "two again"),
            reply("a4", "u4", "fourth"),
        ]
    }

    #[test]
    fn what_a_rewind_took_back_is_not_read() {
        assert_eq!(whole(&rewound()), ["one", "first", "two again", "fourth"]);
    }

    #[test]
    fn a_rewind_seen_as_it_happens_names_the_first_message_taken_back() {
        let mut file = ClaudeFile::new(false, ApiErrorMarking::Tailer);
        file.looked_over();
        let back: Vec<_> = lines(&rewound())
            .iter()
            .flat_map(|(line, end)| file.read(line, *end).took_back)
            .map(|back| back.uuid)
            .collect();
        assert_eq!(back, ["u2"]);
    }

    #[test]
    fn a_message_that_follows_none_takes_nothing_back() {
        let mut rows = rewound();
        rows.push(user("u5", None, "all over"));
        let all = ["one", "first", "two again", "fourth", "all over"];
        assert_eq!(whole(&rows), all);
        let unlinked = ["u1", "u2", "u3"].map(|id| user(id, None, id));
        assert_eq!(whole(&unlinked), ["u1", "u2", "u3"]);
    }

    #[test]
    fn a_rewind_to_right_after_the_first_message_takes_back_what_followed_it() {
        let rows = [
            user("u1", None, "one"),
            user("u2", Some("u1"), "two"),
            user("u3", Some("u1"), "instead"),
        ];
        assert_eq!(whole(&rows), ["one", "instead"]);
    }

    #[test]
    fn a_conversation_open_twice_keeps_what_was_said_in_both() {
        let rows = [
            user("u1", None, "one"),
            reply("a1", "u1", "first"),
            user("u2", Some("a1"), "here"),
            user("u3", Some("a1"), "there"),
            reply("a2", "u2", "to here"),
            reply("a3", "u3", "to there"),
        ];
        assert_eq!(whole(&rows).len(), 6);
    }

    #[test]
    fn calls_in_parallel_and_messages_in_a_row_are_no_rewind() {
        let call = |uuid: &str, parent: &str| {
            json!({"type": "assistant", "uuid": uuid, "parentUuid": parent,
                "message": {"id": "m", "content": [
                    {"type": "tool_use", "id": uuid, "name": "Bash", "input": {}}]}})
        };
        let result = |uuid: &str, call: &str| {
            json!({"type": "user", "uuid": uuid, "parentUuid": call, "message": {"content": [
                {"tool_use_id": call, "type": "tool_result", "content": "ok"}]}})
        };
        let rows = [
            user("u1", None, "one"),
            call("c1", "u1"),
            call("c2", "c1"),
            result("r1", "c1"),
            result("r2", "c2"),
            user("u2", Some("r2"), "[Request interrupted by user]"),
            user("u3", Some("u2"), "next"),
            user("u4", Some("u3"), "and more"),
        ];
        assert_eq!(whole(&rows).len(), 8);
    }

    #[test]
    fn a_row_that_follows_one_not_in_the_file_takes_nothing_back() {
        let rows = [
            user("u1", Some("elsewhere"), "one"),
            reply("a1", "u1", "first"),
            user("u2", Some("elsewhere"), "two"),
        ];
        assert_eq!(whole(&rows), ["one", "first", "two"]);
    }

    #[test]
    fn a_compaction_keeps_what_came_before_and_shows_no_summary() {
        let rows = [
            user("u1", None, "one"),
            reply("a1", "u1", "first"),
            json!({"type": "system", "subtype": "compact_boundary", "uuid": "b", "parentUuid": null,
                "logicalParentUuid": "a1", "compactMetadata": {"trigger": "manual", "preTokens": 9}}),
            json!({"type": "user", "uuid": "s", "parentUuid": "b", "isCompactSummary": true,
                "message": {"role": "user", "content": "This session is being continued"}}),
            user("u2", Some("s"), "two"),
        ];
        let read = whole(&rows);
        assert_eq!(read.len(), 4, "{read:?}");
        assert!(read[2].contains("Compaction"), "{read:?}");
        assert_eq!(read[3], "two");
    }

    #[test]
    fn what_the_cli_puts_in_to_close_a_cut_off_turn_is_not_shown() {
        let mut rows = rewound();
        let mut closing = reply("a5", "a4", "No response requested.");
        closing["message"]["model"] = json!("<synthetic>");
        rows.push(closing);
        assert_eq!(whole(&rows), ["one", "first", "two again", "fourth"]);
    }

    #[test]
    fn a_row_written_twice_is_read_once() {
        let mut rows = rewound();
        rows.push(reply("a4", "u4", "fourth"));
        assert_eq!(whole(&rows), ["one", "first", "two again", "fourth"]);
    }

    /// Messages all sent after the same row, then as many in a row after that
    /// one: each of the latter took back all of the former.
    fn many(messages: usize) -> Vec<Value> {
        let mut rows = vec![user("u", None, "one"), reply("a", "u", "first")];
        let id = |ix: usize| format!("m{ix}");
        rows.extend((0..messages).map(|ix| user(&id(ix), Some("a"), "back again")));
        let before = |ix: usize| {
            if ix > messages {
                id(ix - 1)
            } else {
                "a".into()
            }
        };
        let after = messages..2 * messages;
        rows.extend(after.map(|ix| user(&id(ix), Some(&before(ix)), "and more")));
        rows
    }

    #[test]
    fn each_message_is_told_of_as_taken_back_only_once() {
        for looked_over in [0, 1002, 2002] {
            let rows = lines(&many(1000));
            let mut file = ClaudeFile::new(false, ApiErrorMarking::Tailer);
            for (line, end) in &rows[..looked_over] {
                file.look_over(line, *end);
            }
            file.looked_over();
            let back = rows.iter().map(|(line, end)| file.read(line, *end));
            let back: Vec<String> = back
                .flat_map(|record| record.took_back)
                .map(|back| back.uuid)
                .collect();
            let all: Vec<String> = (0..1000).map(|ix| format!("m{ix}")).collect();
            assert_eq!(back, all, "{looked_over}");
        }
    }

    /// Nothing may be kept or gone through for each two of a file's rows: this
    /// takes a second then, and not minutes and gigabytes.
    #[test]
    fn a_file_of_many_rewinds_is_read_in_little_time() {
        let started = std::time::Instant::now();
        let messages = 20_000;
        let mut rows = many(messages);
        // All of them go on once more, so the conversation was open that often.
        let went_on = (0..messages).map(|ix| reply(&format!("r{ix}"), &format!("m{ix}"), "on"));
        rows.extend(went_on);
        let rows = lines(&rows);
        for (looked_over, shown) in [(0, 3), (2 * messages + 2, 2), (rows.len(), 3)] {
            let mut file = ClaudeFile::new(false, ApiErrorMarking::Tailer);
            for (line, end) in &rows[..looked_over] {
                file.look_over(line, *end);
            }
            file.looked_over();
            let came_back = file.came_back(rows[2 * messages + 1].1).len();
            let all = looked_over == rows.len();
            assert_eq!(came_back, if all { messages } else { 0 });
            let read = rows.iter().map(|(line, end)| file.read(line, *end));
            let items: usize = read.map(|record| record.items.len()).sum();
            assert_eq!(items / messages, shown);
        }
        assert!(started.elapsed().as_secs() < 30, "{:?}", started.elapsed());
    }
}
