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
    file: ChangedFile,
    /// It wrote the whole file. What it replaced, it does not say.
    whole: bool,
}

impl Edit {
    fn new(path: String, change: Change, lines: Lines) -> Self {
        let file = ChangedFile {
            path,
            old_path: None,
            change,
            folder: false,
            shared: false,
            lines,
        };
        Self { file, whole: false }
    }

    /// Its lines, given what it did. By how much a file was written over is
    /// not known.
    fn lines(&self, change: Change) -> Lines {
        self.file
            .lines
            .filter(|_| !self.whole || change == Change::Added)
    }

    /// The file, by the name that `known` has for it.
    fn named(&self, known: &Known) -> Option<ChangedFile> {
        let file = &self.file;
        let old = file.old_path.as_ref();
        Some(ChangedFile {
            path: known.find(&file.path)?,
            old_path: old.map(|old| known.find(old).unwrap_or_else(|| old.clone())),
            lines: self.lines(file.change),
            ..file.clone()
        })
    }
}

/// The files in `input`; none of a call that changes nothing (a read, a
/// search) or does not name its file.
fn edits(input: &Value) -> Vec<Edit> {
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
        let path = text(&change["path"])?;
        let word = kind.as_str().or_else(|| kind["type"].as_str());
        let lines = change["diff"].as_str().and_then(|diff| match word {
            // The file itself, not a patch.
            Some("add") => Some((diff.lines().count(), 0)),
            Some("delete") => Some((0, diff.lines().count())),
            Some("update") => Some(count(edit_pairs(Some(change)))),
            _ => None,
        });
        let to = text(&kind["move_path"]).or_else(|| text(&change["move_path"]));
        let Some(to) = to else {
            return Some(Edit::new(path, Change::of(word), lines));
        };
        let mut edit = Edit::new(to, Change::Renamed, lines);
        edit.file.old_path = Some(path);
        Some(edit)
    });
    let listed: Vec<_> = listed.collect();
    if listed.len() > 1 || listed.iter().any(|edit| edit.file.lines.is_some()) {
        return listed;
    }
    let patch = input.as_str().or_else(|| input["input"].as_str());
    if let Some(patch) = patch.filter(|patch| patch.contains("*** Begin Patch")) {
        return patched(patch);
    }
    let keys = ["file_path", "filePath", "notebook_path", "path"];
    let Some(path) = keys.iter().find_map(|key| text(&input[*key])) else {
        return Vec::new();
    };
    if let (Some(content), None) = (input["content"].as_str(), input.get("old_string")) {
        let lines = Some((content.lines().count(), 0));
        let mut edit = Edit::new(path, Change::Unknown, lines);
        edit.whole = true;
        return vec![edit];
    }
    let pairs = edit_pairs(Some(input));
    if pairs.is_empty() {
        return Vec::new();
    }
    // How often it replaced them it does not say, nor which of the `paths` of a
    // patch has which lines.
    let mut each = input["edits"].as_array().into_iter().flatten();
    let is_vague = input["paths"].is_array()
        || input["replace_all"] == true
        || each.any(|edit| edit["replace_all"] == true);
    let lines = (!is_vague).then(|| count(pairs));
    vec![Edit::new(path, Change::Modified, lines)]
}

/// The files that the headers of a Codex patch in text name.
fn patched(patch: &str) -> Vec<Edit> {
    let mut edits: Vec<Edit> = Vec::new();
    for line in patch.lines() {
        let path_after = |header| line.strip_prefix(header).map(|path| path.trim().to_owned());
        if let Some(path) = path_after("*** Update File: ") {
            edits.push(Edit::new(path, Change::Modified, None));
        } else if let Some(path) = path_after("*** Add File: ") {
            edits.push(Edit::new(path, Change::Added, None));
        } else if let Some(path) = path_after("*** Delete File: ") {
            edits.push(Edit::new(path, Change::Deleted, None));
        } else if let (Some(to), Some(edit)) = (path_after("*** Move to: "), edits.last_mut()) {
            edit.file.old_path = Some(std::mem::replace(&mut edit.file.path, to));
            edit.file.change = Change::Renamed;
        }
    }
    edits
}

/// Whether a call that `said` a path, which can be of its folder, can have
/// meant `path`. On Windows a call may write `/` where the engine has `\`.
fn can_be(path: &str, said: &str) -> bool {
    let said = said.strip_prefix("./").unwrap_or(said);
    let same = |(a, b): (u8, u8)| a == b || (a == b'\\' && b == b'/');
    let Some(start) = path.len().checked_sub(said.len()) else {
        return false;
    };
    let (folder, end) = path.as_bytes().split_at(start);
    end.iter().copied().zip(said.bytes()).all(same)
        && folder
            .last()
            .is_none_or(|last| matches!(last, b'/' | b'\\'))
}

fn name_of(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// The paths that the engine has for files, by the name at their end.
#[derive(Clone, Default)]
struct Known<'a>(HashMap<&'a str, HashSet<&'a str>>);

impl<'a> Known<'a> {
    fn add(&mut self, file: &'a ChangedFile) {
        for path in [Some(&file.path), file.old_path.as_ref()]
            .into_iter()
            .flatten()
        {
            self.0.entry(name_of(path)).or_default().insert(path);
        }
    }

    fn has(&self, path: &str) -> bool {
        (self.0.get(name_of(path))).is_some_and(|paths| paths.contains(path))
    }

    /// The one a call `said`: that very path, or else the one with the least
    /// before it.
    fn find(&self, said: &str) -> Option<String> {
        if self.has(said) {
            return Some(said.to_owned());
        }
        let paths = self.0.get(name_of(said))?.iter();
        let paths = paths.filter(|path| can_be(path, said));
        paths
            .min_by_key(|path| path.len())
            .map(|path| (*path).to_owned())
    }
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

/// A call, and the files its input names.
#[derive(Debug)]
struct Call {
    turn: usize,
    edits: Vec<Edit>,
    /// Whether it went well, once it is over.
    went_well: Option<bool>,
}

impl Call {
    /// The lines of `file`: of the edits of that very path, or else of the one
    /// that says most of it.
    fn lines_of(&self, file: &ChangedFile) -> Lines {
        let said = |path: &String| {
            let said = self.edits.iter().map(|edit| &edit.file.path);
            let said = said.filter(|said| can_be(path, said));
            said.max_by_key(|said| said.len())
        };
        // A patch can name a file it renames by its old name.
        let said = said(&file.path).or_else(|| said(file.old_path.as_ref()?))?;
        let its = self.edits.iter().filter(|edit| edit.file.path == *said);
        its.map(|edit| edit.lines(file.change)).reduce(sum)?
    }
}

/// What the chat as far as it is held says of files.
#[derive(Debug, Default)]
pub struct Log {
    /// When each message that began a turn was sent. Turns count from 1: what
    /// comes before the first message is turn 0.
    began: Vec<Option<String>>,
    calls: Vec<Call>,
    /// Where the call with an id is in `calls`.
    call_at: HashMap<String, usize>,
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
        if let Some(id) = id {
            self.call_at.insert(id.to_owned(), self.calls.len());
        }
        self.calls.push(Call {
            turn: self.began.len(),
            edits: edits(input),
            went_well: None,
        });
    }

    /// What came of the call `id`.
    pub fn result(&mut self, id: &str, is_error: bool, said: &str) {
        let Some(&at) = self.call_at.get(id) else {
            return;
        };
        let call = &mut self.calls[at];
        call.went_well = Some(!is_error);
        if said.starts_with("File created") {
            let whole = call.edits.iter_mut().filter(|edit| edit.whole);
            whole.for_each(|edit| edit.file.change = Change::Added);
        }
    }

    /// A `file` item.
    pub fn file(&mut self, item: &Value) {
        let Some(mut file) = ChangedFile::of(item) else {
            return;
        };
        let id = item["by"]["tool_use_id"].as_str();
        let once = id.map_or_else(|| item["timestamp"].to_string(), str::to_owned);
        if !self.told.insert((once, file.path.clone())) {
            return;
        }
        let turn = match id {
            Some(id) => self.call_at.get(id).map(|&at| {
                file.lines = self.calls[at].lines_of(&file);
                self.calls[at].turn
            }),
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
    }

    /// What there is to show, with what the engine answered.
    pub fn changes(&self, answer: Option<&Answer>) -> Changes {
        // The turn, or `None` for one before those that are held, and the call
        // in it.
        let mut files: Vec<(Option<usize>, usize, ChangedFile)> = Vec::new();
        let mut told = Known::default();
        self.files.iter().for_each(|(_, file)| told.add(file));
        let mut known = told.clone();
        let mut answered: HashSet<(usize, &str)> = HashSet::new();
        for (file, call) in answer.iter().flat_map(|answer| &answer.files) {
            known.add(file);
            // The items are newer, or say the same.
            if told.has(&file.path) {
                continue;
            }
            let at = call.as_ref().and_then(|call| self.call_at.get(call));
            let Some(&at) = at else {
                files.push((None, 0, file.clone()));
                continue;
            };
            let lines = self.calls[at].lines_of(file);
            let file_of_it = ChangedFile {
                lines,
                ..file.clone()
            };
            files.push((Some(self.calls[at].turn), at, file_of_it));
            answered.insert((at, &file.path));
        }
        // The answer has only the last change of each file, and a turn from
        // before there were items has none: its calls say what it changed.
        let has_items: HashSet<usize> = self.files.iter().map(|(turn, _)| *turn).collect();
        let is_all = self.files.is_empty() && answer.is_none();
        for (at, call) in self.calls.iter().enumerate() {
            let counts = match is_all {
                true => call.went_well != Some(false),
                false => call.went_well == Some(true) && !has_items.contains(&call.turn),
            };
            for edit in call.edits.iter().filter(|_| counts) {
                let file = match is_all {
                    true => Some(ChangedFile {
                        lines: edit.lines(edit.file.change),
                        ..edit.file.clone()
                    }),
                    false => edit.named(&known),
                };
                let file = file.filter(|file| !answered.contains(&(at, &file.path)));
                files.extend(file.map(|file| (Some(call.turn), at, file)));
            }
        }
        let items = self.files.iter().cloned();
        files.extend(items.map(|(turn, file)| (Some(turn), usize::MAX, file)));
        files.sort_by_key(|(turn, at, _)| (*turn, *at));

        let of_turns = files.chunk_by(|a, b| a.0 == b.0).rev();
        let turns = of_turns.map(|files| {
            let turn = files[0].0;
            let more = self.more.iter().filter(|(of, _)| Some(*of) == turn);
            TurnChanges {
                is_held: turn.is_some(),
                files: merged(files.iter().map(|(.., file)| file.clone())),
                more: more.map(|(_, more)| more).sum(),
            }
        });
        let turns: Vec<_> = turns.collect();
        let counted: u64 = self.more.iter().map(|(_, more)| more).sum();
        // The engine counts those of the items too.
        let more = answer.map_or(0, |answer| answer.more).max(counted);
        Changes {
            turns,
            earlier: more - counted,
            count: merged(files.into_iter().map(|(.., file)| file)).len() as u64 + more,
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
    /// How many files changed in all of the chat.
    pub count: u64,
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
