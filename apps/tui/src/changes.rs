//! The files an agent changed, for the Changes pane.
//!
//! The engine says them: as `file` items of the chat and, for an older chat
//! that has none, when it is asked ([`Answer`]). What the calls themselves say
//! ([`Edit`]) gives the numbers of lines, and the files where the engine is too
//! old for both.
//!
//! This is what the agent did, which is a different question from what the
//! work tree looks like now: a file it edited and then reverted is here.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::types::edit_pairs;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Added,
    Modified,
    Deleted,
    Renamed,
    /// Nobody said, or a later version has another word.
    Unknown,
}

impl Change {
    fn of(word: Option<&str>) -> Self {
        match word {
            Some("added" | "add") => Self::Added,
            Some("modified" | "update") => Self::Modified,
            Some("deleted" | "delete") => Self::Deleted,
            Some("renamed") => Self::Renamed,
            _ => Self::Unknown,
        }
    }
}

/// Lines added and removed; `None` where nobody gave them.
pub type Lines = Option<(usize, usize)>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: String,
    /// Where it was before it was renamed.
    pub old_path: Option<String>,
    pub change: Change,
    /// No tool named it, but it was different after the turn.
    pub folder: bool,
    /// Other agents worked in that folder too.
    pub shared: bool,
    pub lines: Lines,
}

impl ChangedFile {
    /// A `file` item, or a file of the engine's answer.
    fn of(file: &Value) -> Option<Self> {
        let text = |key: &str| file[key].as_str().filter(|path| !path.is_empty());
        Some(Self {
            path: text("path")?.to_owned(),
            old_path: text("old_path").map(str::to_owned),
            change: Change::of(text("change")),
            folder: file["via"] == "folder",
            shared: file["shared"] == true,
            lines: None,
        })
    }

    /// [`short`] of its path.
    pub fn short_path(&self) -> String {
        short(&self.path)
    }

    /// [`short`] of the name it had, when it was renamed.
    pub fn short_old_path(&self) -> Option<String> {
        let old = self.old_path.as_deref();
        old.filter(|_| self.change == Change::Renamed).map(short)
    }
}

/// The last two parts of a path, enough to tell files apart without eating the
/// row, with nothing in it that a terminal would act on.
fn short(path: &str) -> String {
    let parts: Vec<&str> = path.rsplitn(3, ['/', '\\']).take(2).collect();
    let parts: Vec<&str> = parts.into_iter().rev().filter(|p| !p.is_empty()).collect();
    crate::alerts::plain(&parts.join("/"))
}

/// What the input of a call says of a file it changes.
#[derive(Debug)]
struct Edit {
    call: String,
    turn: usize,
    path: String,
    change: Change,
    /// It wrote the whole file. What it replaced, it does not say.
    whole: bool,
    lines: Lines,
    failed: bool,
}

/// The files in `input`, each with its lines; none of a call that changes
/// nothing (a read, a search) or does not name its file.
fn edits(input: &Value) -> Vec<(String, Change, bool, Lines)> {
    let text = |value: &Value| {
        let text = value.as_str().map(str::trim).unwrap_or_default();
        Some(text.to_owned()).filter(|text| !text.is_empty())
    };
    let count = |pairs: Vec<(String, String)>| {
        pairs.iter().fold((0, 0), |(added, removed), (old, new)| {
            (added + new.lines().count(), removed + old.lines().count())
        })
    };
    // Codex says each file for itself.
    let changes = input["changes"].as_array().into_iter().flatten();
    let listed = changes.filter_map(|change| {
        let kind = &change["kind"];
        let to = text(&kind["move_path"]).or_else(|| text(&change["move_path"]));
        let path = to.clone().or_else(|| text(&change["path"]))?;
        let word = kind.as_str().or_else(|| kind["type"].as_str());
        let kind = if to.is_some() {
            Change::Renamed
        } else {
            Change::of(word)
        };
        let lines = change["diff"].as_str().and_then(|diff| match word {
            // The file itself, not a patch.
            Some("add") => Some((diff.lines().count(), 0)),
            Some("delete") => Some((0, diff.lines().count())),
            Some("update") => Some(count(edit_pairs(Some(change)))),
            _ => None,
        });
        Some((path, kind, false, lines))
    });
    let listed: Vec<_> = listed.collect();
    let several = listed.len() > 1;
    if listed.iter().any(|(_, _, _, lines)| lines.is_some()) || several {
        return listed;
    }
    let keys = ["file_path", "notebook_path", "path"];
    let Some(path) = keys.iter().find_map(|key| text(&input[*key])) else {
        return Vec::new();
    };
    if let (Some(content), None) = (input["content"].as_str(), input.get("old_string")) {
        let lines = Some((content.lines().count(), 0));
        return vec![(path, Change::Unknown, true, lines)];
    }
    let pairs = edit_pairs(Some(input));
    if pairs.is_empty() {
        return Vec::new();
    }
    // How often it replaced them it does not say, nor which of the `paths` of a
    // patch has which lines.
    let is_vague = input["replace_all"] == true || input["paths"].is_array();
    let lines = (!is_vague).then(|| count(pairs));
    vec![(path, Change::Modified, false, lines)]
}

/// Whether a call that `said` a path, which can be of its folder, meant `path`.
fn is_same(path: &str, said: &str) -> bool {
    let said = said.strip_prefix("./").unwrap_or(said);
    path.strip_suffix(said)
        .is_some_and(|folder| folder.is_empty() || folder.ends_with(['/', '\\']))
}

/// A UTC time that sorts as text. `None` for any other: then the place of an
/// item says more than its time.
fn utc(timestamp: &Value) -> Option<String> {
    let time = timestamp.as_str()?;
    let time = time
        .strip_suffix('Z')
        .or_else(|| time.strip_suffix("+00:00"))?;
    let time = match time.contains('.') {
        true => time.trim_end_matches('0').trim_end_matches('.'),
        false => time,
    };
    Some(time.to_owned())
}

/// What the chat as far as it is held says of files.
#[derive(Debug, Default)]
pub struct Log {
    /// When each message that began a turn was sent. Turns count from 1: what
    /// comes before the first message is turn 0.
    began: Vec<Option<String>>,
    /// The turn of each call.
    calls: HashMap<String, usize>,
    edits: Vec<Edit>,
    files: Vec<(usize, ChangedFile)>,
    /// Files an item only counts.
    more: Vec<(usize, u64)>,
    /// A reconnect can tell an item twice.
    told: HashSet<(String, String)>,
}

impl Log {
    /// A message that begins a turn.
    pub fn message(&mut self, item: &Value) {
        self.began.push(utc(&item["timestamp"]));
    }

    pub fn call(&mut self, id: Option<&str>, input: &Value) {
        let turn = self.began.len();
        if let Some(id) = id {
            self.calls.insert(id.to_owned(), turn);
        }
        let edits = edits(input).into_iter();
        self.edits
            .extend(edits.map(|(path, change, whole, lines)| Edit {
                call: id.unwrap_or_default().to_owned(),
                turn,
                path,
                change,
                whole,
                lines,
                failed: false,
            }));
    }

    /// The call `id` changed nothing.
    pub fn failed(&mut self, id: &str) {
        let of_it = self.edits.iter_mut().filter(|edit| edit.call == id);
        of_it.for_each(|edit| edit.failed = true);
    }

    /// A `file` item; whether it says anything new.
    pub fn file(&mut self, item: &Value) -> bool {
        let Some(mut file) = ChangedFile::of(item) else {
            return false;
        };
        let call = item["by"]["tool_use_id"].as_str();
        let once = match call {
            Some(call) => call.to_owned(),
            None => item["timestamp"].to_string(),
        };
        if !self.told.insert((once, file.path.clone())) {
            return false;
        }
        let turn = match call {
            Some(call) => {
                file.lines = self.lines_of(&file, |edit| edit.call == call);
                self.calls.get(call).copied()
            }
            // The folder is looked at when the turn is over, and the next may
            // have begun.
            None => utc(&item["timestamp"]).map(|at| {
                let later = |sent: &&Option<String>| sent.as_ref().is_some_and(|sent| *sent > at);
                self.began.len() - self.began.iter().rev().take_while(later).count()
            }),
        };
        let turn = turn.unwrap_or(self.began.len());
        if let Some(more) = item["more"].as_u64().filter(|more| *more > 0) {
            self.more.push((turn, more));
        }
        self.files.push((turn, file));
        true
    }

    /// The lines of `file` in those of the edits that `are` its.
    fn lines_of(&self, file: &ChangedFile, are: impl Fn(&Edit) -> bool) -> Lines {
        let names = || [Some(&file.path), file.old_path.as_ref()];
        let its = self.edits.iter().filter(|edit| {
            let is_it = |path: &String| is_same(path, &edit.path);
            !edit.failed && are(edit) && names().into_iter().flatten().any(is_it)
        });
        // By how much a file was written over is not known.
        let lines = its.map(|edit| match edit.whole && file.change != Change::Added {
            true => None,
            false => edit.lines,
        });
        lines.reduce(sum).flatten()
    }

    /// What there is to show, with what the engine answered.
    pub fn changes(&self, answer: Option<&Answer>) -> Changes {
        // The turn, or `None` for one before those that are held.
        let mut files: Vec<(Option<usize>, ChangedFile)> = Vec::new();
        let told = self.files.iter().map(|(_, file)| file);
        let told = told.flat_map(|file| [Some(&file.path), file.old_path.as_ref()]);
        let told: HashSet<&String> = told.flatten().collect();
        for (file, call) in answer.iter().flat_map(|answer| &answer.files) {
            // The items are newer, or say the same.
            if told.contains(&file.path) {
                continue;
            }
            let mut file = file.clone();
            let turn = call.as_ref().and_then(|call| self.calls.get(call)).copied();
            if let Some(turn) = turn {
                file.lines = self.lines_of(&file, |edit| edit.turn == turn);
            }
            files.push((turn, file));
        }
        let items = self.files.iter().cloned();
        files.extend(items.map(|(turn, file)| (Some(turn), file)));
        if self.files.is_empty() && answer.is_none() {
            let edits = self.edits.iter().filter(|edit| !edit.failed);
            files = edits
                .map(|edit| {
                    let file = ChangedFile {
                        path: edit.path.clone(),
                        old_path: None,
                        change: edit.change,
                        folder: false,
                        shared: false,
                        lines: edit.lines,
                    };
                    (Some(edit.turn), file)
                })
                .collect();
        }
        files.sort_by_key(|(turn, _)| *turn);
        let of_turns = files.chunk_by(|(a, _), (b, _)| a == b).rev();
        let turns = of_turns.map(|files| {
            let turn = files[0].0;
            let more = self.more.iter().filter(|(of, _)| Some(*of) == turn);
            TurnChanges {
                is_held: turn.is_some(),
                files: merged(files.iter().map(|(_, file)| file.clone())),
                more: more.map(|(_, more)| more).sum(),
            }
        });
        let turns: Vec<_> = turns.collect();
        let counted: u64 = self.more.iter().map(|(_, more)| more).sum();
        Changes {
            turns,
            // The engine counts those of the items too.
            earlier: answer.map_or(0, |answer| answer.more.saturating_sub(counted)),
            session: merged(files.into_iter().map(|(_, file)| file)),
        }
    }
}

fn sum(a: Lines, b: Lines) -> Lines {
    a.zip(b).map(|(a, b)| (a.0 + b.0, a.1 + b.1))
}

/// The lines of all `files` together, if all of them have some.
pub fn total(files: &[ChangedFile]) -> Lines {
    files
        .iter()
        .map(|file| file.lines)
        .reduce(sum)
        .unwrap_or_default()
}

/// Each of `files`, which are in the order they changed, once: as the last
/// change left it, the newest first.
fn merged(files: impl Iterator<Item = ChangedFile>) -> Vec<ChangedFile> {
    let mut all: Vec<Option<ChangedFile>> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for mut file in files {
        let mut take = |path: &String| all[at.remove(path)?].take();
        let before = take(&file.path);
        let old = match (file.change, &file.old_path) {
            (Change::Renamed, Some(old)) => take(old),
            _ => None,
        };
        for earlier in before.iter().chain(&old) {
            file.lines = sum(file.lines, earlier.lines);
        }
        let was = before.as_ref().map(|before| before.change);
        match (file.change, old, before) {
            (Change::Renamed, Some(old), _) if old.change == Change::Added => {
                file.old_path = None;
                file.change = match was {
                    None | Some(Change::Added) => Change::Added,
                    Some(_) => Change::Modified,
                };
            }
            (Change::Renamed, Some(old), _) if old.change == Change::Renamed => {
                file.old_path = old.old_path;
            }
            (Change::Renamed | Change::Deleted, ..) | (_, _, None) => {}
            (now, _, Some(before)) => {
                // The tool that named it says more than the folder.
                file.folder &= before.folder;
                file.shared &= file.folder;
                file.change = match before.change {
                    Change::Deleted => Change::Modified,
                    Change::Added => Change::Added,
                    Change::Renamed => {
                        file.old_path = before.old_path;
                        Change::Renamed
                    }
                    was if matches!(now, Change::Added | Change::Unknown) => was,
                    _ => now,
                };
            }
        }
        if file.old_path.as_ref() == Some(&file.path) {
            (file.change, file.old_path) = (Change::Modified, None);
        }
        at.insert(file.path.clone(), all.len());
        all.push(Some(file));
    }
    all.into_iter().rev().flatten().collect()
}

/// What the Changes pane shows.
#[derive(Debug, Default)]
pub struct Changes {
    /// The turns that changed something, newest first.
    pub turns: Vec<TurnChanges>,
    /// Files that are only counted and belong to none of them.
    pub earlier: u64,
    /// Every file once.
    pub session: Vec<ChangedFile>,
}

#[derive(Debug)]
pub struct TurnChanges {
    /// Whether it is a turn of the chat as far as it is held here, and not all
    /// that came before.
    pub is_held: bool,
    pub files: Vec<ChangedFile>,
    /// How many more there were.
    pub more: u64,
}

impl Changes {
    /// How many files there are only the number of.
    pub fn more(&self) -> u64 {
        self.earlier + self.turns.iter().map(|turn| turn.more).sum::<u64>()
    }
}

/// What the engine answered for the whole chat
/// (`GET /sessions/:id/changed-files`).
#[derive(Debug, Default)]
pub struct Answer {
    /// Each with the call that changed it.
    files: Vec<(ChangedFile, Option<String>)>,
    more: u64,
    /// Why files that commands changed are not in it, if they are not.
    pub unchecked: Option<String>,
}

impl Answer {
    /// `None` for what is no such answer.
    pub fn of(reply: &Value) -> Option<Self> {
        let files = reply["files"].as_array()?.iter().filter_map(|file| {
            let call = file["tool_use_id"].as_str().map(str::to_owned);
            Some((ChangedFile::of(file)?, call))
        });
        let commands = &reply["commands"];
        let why = || crate::alerts::plain(commands["reason"].as_str().unwrap_or_default());
        Some(Self {
            files: files.collect(),
            more: reply["more"].as_u64().unwrap_or_default(),
            unchecked: (commands["checked"] == false).then(why),
        })
    }
}

#[cfg(test)]
mod tests;
