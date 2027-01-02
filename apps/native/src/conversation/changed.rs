//! The files an agent changed, as the engine tells of them: `file` items
//! beside what was said, and for a chat from before it wrote those,
//! `sessions.changedFiles` of one turn. Which tool call changed what is the
//! engine's to say; a call is only looked at to know whether to ask.
use std::borrow::Borrow;
use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    presentation::{Tool, tool_name},
    transcript::{Item, Row},
};

/// Longest path kept: a cut one would name another file.
const MAX_PATH: usize = 4096;
/// Files listed of one turn. The rest are counted.
const MAX_FILES: usize = 1_000;

/// One file, and what happened to it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedFile {
    /// As the machine it is on knows it, mostly the whole path.
    pub path: String,
    pub old_path: Option<String>,
    /// `added`, `modified`, `deleted` or `renamed`; anything else is not
    /// known.
    pub change: String,
    /// No tool call names it: it was different after the turn.
    pub during: bool,
    /// Other agents worked in the folder too.
    pub shared: bool,
}

/// What a turn changed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedFiles {
    pub files: Vec<ChangedFile>,
    /// How many more there were.
    pub more: u64,
}

fn path(value: &Value) -> Option<String> {
    let path = value.as_str().filter(|path| path.len() <= MAX_PATH)?;
    (!path.is_empty() && !path.chars().any(char::is_control)).then(|| path.to_owned())
}

impl ChangedFile {
    fn read(
        (at, old, change): (&Value, &Value, &Value),
        during: bool,
        shared: bool,
    ) -> Option<Self> {
        Some(Self {
            path: path(at)?,
            old_path: path(old),
            change: match change.as_str() {
                Some(known @ ("added" | "modified" | "deleted" | "renamed")) => known.to_owned(),
                _ => String::new(),
            },
            during,
            shared,
        })
    }

    /// The change as one letter, as a recorded turn's files have it. `None`
    /// where the agent did not say whether the file was new.
    pub fn letter(&self) -> Option<&'static str> {
        match self.change.as_str() {
            "added" => Some("A"),
            "modified" => Some("M"),
            "deleted" => Some("D"),
            "renamed" => Some("R"),
            _ => None,
        }
    }

    /// What to know of a file that no tool call names.
    pub fn note(&self) -> Option<&'static str> {
        match (self.during, self.shared) {
            (false, _) => None,
            (true, false) => Some("changed during this turn"),
            (true, true) => Some("changed during this turn, maybe by another agent"),
        }
    }

    pub fn bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.path.len()
            + self.old_path.as_ref().map_or(0, String::len)
            + self.change.len()
    }
}

impl ChangedFiles {
    /// What a `file` item says.
    pub fn from_item(item: &Item) -> Option<Self> {
        if item.kind != "file" {
            return None;
        }
        let file = ChangedFile::read(
            (&item.path, &item.old_path, &item.change),
            item.via == "folder",
            item.shared == true,
        )?;
        Some(Self {
            files: vec![file],
            more: item.more.as_u64().unwrap_or(0),
        })
    }

    /// `sessions.changedFiles`.
    pub fn parse(reply: &Value) -> Option<Self> {
        let entries = reply["files"].as_array()?;
        let files = entries.iter().take(MAX_FILES).filter_map(|entry| {
            ChangedFile::read(
                (&entry["path"], &entry["old_path"], &entry["change"]),
                // A tool of the agent's may have changed it before.
                entry["via"] == "folder" && entry["edited"] != true,
                entry["shared"] == true,
            )
        });
        Some(Self {
            files: files.collect(),
            more: reply["more"].as_u64().unwrap_or(0)
                + entries.len().saturating_sub(MAX_FILES) as u64,
        })
    }

    /// Everything the rows of one turn say, each file once, as the engine
    /// puts the calls of a turn together (claudemon's `changed_files::Files`).
    pub fn of_turn<R: Borrow<Row>>(rows: impl IntoIterator<Item = R>) -> Self {
        let mut all = Turn::default();
        let mut more = 0;
        for row in rows {
            let row: &Row = row.borrow();
            if let Some(files) = &row.files {
                more += files.more;
                files.files.iter().for_each(|file| all.add(file.clone()));
            }
        }
        let mut files: Vec<_> = all.files.into_iter().flatten().collect();
        more += files.len().saturating_sub(MAX_FILES) as u64;
        files.truncate(MAX_FILES);
        Self { files, more }
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// All of them, listed or not.
    pub fn count(&self) -> u64 {
        self.files.len() as u64 + self.more
    }

    pub fn bytes(&self) -> usize {
        self.files.iter().map(ChangedFile::bytes).sum()
    }

    /// Put what `more` says behind this.
    pub fn append(&mut self, more: Self) {
        self.files.extend(more.files);
        self.more += more.more;
    }
}

/// The files of one turn in the order they were last changed.
#[derive(Default)]
struct Turn {
    /// `None` where one was that changed again.
    files: Vec<Option<ChangedFile>>,
    /// Where the file with a path is.
    at: HashMap<String, usize>,
}

impl Turn {
    fn take(&mut self, path: &str) -> Option<ChangedFile> {
        self.files[self.at.remove(path)?].take()
    }

    fn add(&mut self, mut file: ChangedFile) {
        let before = self.take(&file.path);
        let mut named = before.as_ref().is_some_and(|before| !before.during);
        if file.change == "renamed" {
            if let Some(old) = file.old_path.as_deref().and_then(|old| self.take(old)) {
                named |= !old.during;
                // It came to be here, or had yet another name.
                match old.change.as_str() {
                    "added" => {
                        let was_there = before.is_some_and(|before| before.change != "added");
                        file.change = if was_there { "modified" } else { "added" }.into();
                        file.old_path = None;
                    }
                    "renamed" => file.old_path = old.old_path,
                    _ => {}
                }
            }
            if file.old_path.as_deref() == Some(&file.path) {
                (file.change, file.old_path) = ("modified".into(), None);
            }
        } else if let Some(before) = before {
            match (before.change.as_str(), file.change.as_str()) {
                // Its first name is gone too.
                ("renamed", "deleted") => file.old_path = before.old_path,
                (_, "deleted") => {}
                ("renamed", _) => {
                    (file.change, file.old_path) = (before.change, before.old_path);
                }
                // Gone and back.
                ("deleted", _) => file.change = "modified".into(),
                // "Added" can be written over what was there.
                ("added", _) | (_, "added" | "") => file.change = before.change,
                _ => {}
            }
        }
        // The folder may only show what a tool did to it.
        file.during &= !named;
        file.shared &= file.during;
        self.at.insert(file.path.clone(), self.files.len());
        self.files.push(Some(file));
    }
}

/// Whether a call may have edited files, by any name that the engine knows an
/// edit under.
fn edits(tool: &Tool) -> bool {
    let name = tool.name.to_ascii_lowercase();
    tool.category() == "Edit"
        || matches!(
            tool_name(&name),
            "create" | "replace" | "str_replace" | "replace_file_content"
                | "multi_replace_file_content" | "write_to_file" | "filechange"
        )
        // A patch put through a shell.
        || ((tool.category() == "Command" || name == "local_shell")
            && tool.input.contains("apply_patch"))
}

/// Whether these rows hold an edit that the engine has told nothing of: the
/// chat is from before it did, and has to be asked about. One that failed
/// changed nothing.
pub fn untold<R: Borrow<Row>>(rows: impl IntoIterator<Item = R>) -> bool {
    let mut edited = false;
    for row in rows {
        let row: &Row = row.borrow();
        if row.files.is_some() {
            return false;
        }
        edited |= row
            .tool
            .as_ref()
            .is_some_and(|tool| tool.complete && !tool.is_error && edits(tool));
    }
    edited
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(path: &str, change: &str, via: &str) -> Row {
        let item = json!({"kind": "file", "id": path, "path": path, "change": change,
            "via": via, "link": {"open": "file", "target": path}});
        let item: Item = serde_json::from_value(item).unwrap();
        Row {
            files: ChangedFiles::from_item(&item).map(Box::new),
            ..Default::default()
        }
    }

    fn listed(rows: &[Row]) -> Vec<(String, String, bool)> {
        ChangedFiles::of_turn(rows)
            .files
            .into_iter()
            .map(|file| (file.path, file.change, file.during))
            .collect()
    }

    #[test]
    fn the_shared_cases_are_read_as_they_come() {
        let cases = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../contracts/schemas/chat-item-cases.json"
        ));
        let cases: Value = serde_json::from_str(cases).unwrap();
        let mut read = Vec::new();
        for case in cases["cases"].as_array().unwrap() {
            let item: Item = serde_json::from_value(case["item"].clone()).unwrap();
            if let Some(mut files) = ChangedFiles::from_item(&item) {
                let file = files.files.remove(0);
                read.push((
                    file.old_path.clone(),
                    file.letter(),
                    file.note(),
                    files.more,
                ));
            }
        }
        let note = "changed during this turn, maybe by another agent";
        assert_eq!(
            read,
            [
                (Some("/w/src/b.rs".to_owned()), Some("R"), Some(note), 7),
                (None, Some("M"), None, 0),
            ]
        );
    }

    #[test]
    fn a_turn_lists_each_file_once_with_what_became_of_it() {
        let say = |path: &str, change: &str, during| (path.to_owned(), change.to_owned(), during);
        let rows = [
            row("/w/a", "added", "tool"),
            row("/w/b", "modified", "folder"),
            row("/w/a", "modified", "tool"),
            // A tool edited it, and the folder shows it too.
            row("/w/c", "modified", "tool"),
            row("/w/c", "modified", "folder"),
        ];
        assert_eq!(
            listed(&rows),
            [
                say("/w/b", "modified", true),
                say("/w/a", "added", false),
                say("/w/c", "modified", false),
            ]
        );
    }

    /// As the engine's own merge has it, which answers for older chats.
    #[test]
    fn changes_of_one_file_add_up() {
        let moved = |from: &str, to: &str| {
            let mut row = row(to, "renamed", "tool");
            row.files.as_mut().unwrap().files[0].old_path = Some(from.into());
            row
        };
        let said = |rows: &[Row]| {
            let files = ChangedFiles::of_turn(rows).files;
            let said = files.iter().map(|file| {
                let from = file.old_path.as_deref().unwrap_or("");
                format!("{} {from}>{}", file.change, file.path)
            });
            said.collect::<Vec<_>>()
        };
        let on = |change: &str| row("a", change, "tool");
        for (rows, want) in [
            (vec![on("deleted"), on("added")], "modified >a"),
            (
                vec![on("deleted"), on("added"), on("deleted")],
                "deleted >a",
            ),
            (vec![on("modified"), on("added")], "modified >a"),
            (vec![on("modified"), on("")], "modified >a"),
            (vec![moved("a", "b"), moved("b", "c")], "renamed a>c"),
            (vec![moved("a", "b"), moved("b", "a")], "modified >a"),
            (vec![on("added"), moved("a", "b")], "added >b"),
            (vec![moved("b", "a"), on("modified")], "renamed b>a"),
            (vec![moved("b", "a"), on("deleted")], "deleted b>a"),
            (
                vec![
                    on("modified"),
                    row("b", "modified", "tool"),
                    moved("a", "b"),
                ],
                "renamed a>b",
            ),
        ] {
            assert_eq!(said(&rows), [want]);
        }
    }

    #[test]
    fn a_reply_about_an_older_chat_says_the_same() {
        let reply = json!({"files": [
            {"path": "/w/a", "change": "unknown", "via": "tool", "item": 3},
            {"path": "/w/b", "change": "modified", "via": "folder", "edited": true, "item": 4},
            {"path": 7}], "more": 2});
        let files = ChangedFiles::parse(&reply).unwrap();
        assert_eq!(files.count(), 4);
        assert_eq!(files.files[0].letter(), None);
        assert!(files.files.iter().all(|file| file.note().is_none()));
        assert_eq!(ChangedFiles::parse(&json!({})), None);
    }

    #[test]
    fn only_an_edit_nobody_told_of_is_asked_about() {
        let edit = |complete, is_error| Row {
            tool: Some(crate::conversation::presentation::Tool {
                name: "Edit".into(),
                complete,
                is_error,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(untold([edit(true, false)]));
        let named = |name: &str, input: &str| {
            let mut row = edit(true, false);
            let tool = row.tool.as_mut().unwrap();
            (tool.name, tool.input) = (name.into(), input.into());
            untold([row])
        };
        assert!(named("create", "") && named("replace_file_content", ""));
        assert!(named("exec_command", "{\"cmd\":\"apply_patch <<'EOF'\"}"));
        assert!(named("local_shell", "{\"command\":[\"apply_patch\"]}"));
        assert!(!named("exec_command", "{\"cmd\":\"ls\"}") && !named("Read", ""));
        assert!(!untold([edit(true, true), edit(false, false)]));
        assert!(!untold([
            edit(true, false),
            row("/w/a", "modified", "tool")
        ]));
    }
}
