//! Claude Code's transcript as a chat's file (see [`super::file`]).
//!
//! The transcript is a tree written in the order things happened: every row
//! names the one it follows (`parentUuid`). Going back to an earlier message
//! deletes nothing. The next message simply follows the row before that one,
//! and the rows taken back stay in the file. Nothing marks them, so this
//! finds them: two of the user's messages that follow the same reply cannot
//! both be in the chat, unless both go on (the conversation was open twice).
//! Everything else is in the chat in file order, also where the tree has more
//! than one branch: calls made in parallel do that. A compaction starts a tree
//! of its own and names the row it came after.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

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
    kind: Kind,
    taken_back: bool,
    /// Where its line ends: a later line with the same uuid repeats it.
    end: u64,
}

/// A message of the user's, with what finds it in the chat.
struct Said {
    row: u32,
    uuid: String,
    at: Option<String>,
}

pub struct ClaudeFile {
    /// A subagent's own transcript: its rows are all marked as a sidechain.
    child: bool,
    marking: ApiErrorMarking,
    rows: Vec<Row>,
    index: HashMap<u64, u32>,
    /// The user's messages by the row they follow.
    said: HashMap<u32, Vec<Said>>,
    /// Message `.0` took back `.1`, once the whole file is known.
    went_back: Vec<(u32, u32)>,
    /// The same, but both went on after that.
    open_twice: Vec<(u32, u32)>,
    looked_over: bool,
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
            went_back: Vec::new(),
            open_twice: Vec::new(),
            looked_over: false,
            reader: RowReader::default(),
        }
    }

    fn parse<'a>(&self, line: &'a [u8]) -> Option<Place<'a>> {
        let row: Place<'a> = serde_json::from_slice(line).ok()?;
        (row.sidechain != Some(true) || self.child).then_some(row)
    }

    /// Put the row into the tree. Its index, and the messages it takes back
    /// if nothing follows them any more.
    fn add(&mut self, row: &Place<'_>, end: u64) -> Option<(u32, Vec<u32>)> {
        let uuid = row.uuid.as_deref()?;
        let id = record_id(uuid);
        if let Some(known) = self.index.get(&id) {
            return Some((*known, Vec::new()));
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
        self.rows.push(Row {
            parent: parent.unwrap_or(NONE),
            kind,
            taken_back: parent
                .filter(|parent| *parent != NONE)
                .is_some_and(|parent| self.rows[parent as usize].taken_back),
            end,
        });
        let mut takes_back = Vec::new();
        if let (Kind::Said, Some(_)) = (kind, parent) {
            let (base, path) = self.follows(ix);
            let there = self.said.entry(base).or_default();
            takes_back.extend(
                there
                    .iter()
                    .map(|said| said.row)
                    .filter(|said| !path.contains(said) && !self.rows[*said as usize].taken_back),
            );
            there.push(Said {
                row: ix,
                uuid: uuid.to_owned(),
                at: row.timestamp.as_deref().map(str::to_owned),
            });
        }
        Some((ix, takes_back))
    }

    /// The row the message `ix` follows, and those passed on the way there.
    fn follows(&self, ix: u32) -> (u32, Vec<u32>) {
        let mut path = Vec::new();
        let mut at = self.rows[ix as usize].parent;
        // A parent is always an earlier row, so this ends.
        while at != NONE && self.rows[at as usize].kind != Kind::Base {
            path.push(at);
            at = self.rows[at as usize].parent;
        }
        (at, path)
    }

    fn said_at(&self, row: u32) -> Option<TakenBack> {
        let said = self.said.values().flatten().find(|said| said.row == row)?;
        Some(TakenBack {
            uuid: said.uuid.clone(),
            at: said.at.clone(),
        })
    }

    /// `row` was taken back, with what followed it so far.
    fn take_back(&mut self, row: u32) {
        self.rows[row as usize].taken_back = true;
        for ix in row as usize + 1..self.rows.len() {
            let parent = self.rows[ix].parent;
            if parent != NONE && self.rows[parent as usize].taken_back {
                self.rows[ix].taken_back = true;
            }
        }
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
        let (ix, takes_back) = self.add(&row, end)?;
        let back = takes_back.into_iter().map(|said| (ix, said));
        self.went_back.extend(back);
        row.uuid.as_deref().map(record_id)
    }

    fn looked_over(&mut self) {
        self.looked_over = true;
        // The last row of each one's own branch.
        let mut last: Vec<u32> = (0..self.rows.len() as u32).collect();
        for ix in (0..self.rows.len()).rev() {
            let parent = self.rows[ix].parent;
            if parent != NONE {
                last[parent as usize] = last[parent as usize].max(last[ix]);
            }
        }
        (self.went_back, self.open_twice) = std::mem::take(&mut self.went_back)
            .into_iter()
            .partition(|(by, said)| last[*said as usize] < *by);
        for (_, said) in self.went_back.clone() {
            self.take_back(said);
        }
    }

    fn came_back(&self, from: u64) -> HashSet<u64> {
        let known = self.rows.partition_point(|row| row.end <= from);
        let mut back = HashSet::new();
        for (by, said) in &self.open_twice {
            if *by as usize >= known {
                continue;
            }
            // What `said` had come to by then.
            let mut branch = vec![*said];
            let rows = self.rows.iter().enumerate().take(known);
            for (ix, row) in rows.skip(*said as usize + 1) {
                if branch.binary_search(&row.parent).is_ok() {
                    branch.push(ix as u32);
                }
            }
            if branch.last() < Some(by) {
                back.extend(branch.into_iter().map(|ix| self.rows[ix as usize].end));
            }
        }
        back
    }

    fn read(&mut self, line: &[u8], end: u64) -> Record {
        let mut record = Record::default();
        if let Some(row) = self.parse(line) {
            let known = self.rows.len();
            if let Some((ix, takes_back)) = self.add(&row, end) {
                record.id = row.uuid.as_deref().map(record_id);
                let back: Vec<u32> = if (ix as usize) < known {
                    let row = &self.rows[ix as usize];
                    if row.taken_back || row.end != end {
                        return record;
                    }
                    let by_this = self.went_back.iter().filter(|(by, _)| *by == ix);
                    by_this.map(|(_, said)| *said).collect()
                } else {
                    record.brings_back = self.rows[ix as usize].taken_back;
                    // Written just now: nothing can have gone on after it.
                    takes_back.iter().for_each(|said| self.take_back(*said));
                    takes_back
                };
                // The first of them that is shown is where the chat is cut.
                let back = back.into_iter().filter_map(|said| self.said_at(said));
                record.took_back = back.collect();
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
    fn a_rewind_to_the_first_message_takes_everything_back() {
        let mut rows = rewound();
        rows.push(user("u5", None, "all over"));
        assert_eq!(whole(&rows), ["all over"]);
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
}
