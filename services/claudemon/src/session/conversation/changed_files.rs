//! Which files an agent changed: the one answer for every provider.
//!
//! - [`changed_files`] reads a tool call and its result. As they come it makes
//!   the `file` items of the chat ([`of_result`]), and of an older chat, which
//!   has none, it is asked later ([`Gather`]).
//! - What a command did to files, no call says. The turn checkpoints add those
//!   files as the folder shows them ([`folder_items`], `via: "folder"`).
//! - [`Gather`] puts both together, one entry for each file.
//!
//! A call that failed, was refused or has no result changed nothing as far as
//! it says. Some patches fail half way and leave the first files changed: the
//! folder shows those.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use serde::Serialize;
use serde_json::Value;

use super::{decisions, By, ConversationItem, FileChange, Link, Linked, Opens, TailLog, Via, Who};

/// `file` items that one call or turn gives at most; the last one says how
/// many more there were.
pub const MOST: usize = 100;

#[cfg(test)]
mod tests;

/// One file, and what happened to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Changed {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub change: FileChange,
}

impl Changed {
    pub fn new(path: impl Into<String>, change: FileChange) -> Self {
        Self {
            path: path.into(),
            old_path: None,
            change,
        }
    }
}

/// The files that the call of the tool `name` with `input` changed, given what
/// came of it. Relative paths are of `cwd`, the session's folder; without one
/// they stay as they are.
pub fn changed_files(
    name: &str,
    input: &Value,
    (result, is_error): (&str, bool),
    cwd: Option<&str>,
) -> Vec<Changed> {
    if is_error {
        return Vec::new();
    }
    let mut files = match is_patch(name) {
        true => listed(input),
        false => Vec::new(),
    };
    if files.is_empty() {
        files = match patch_in(name, input) {
            Some(patch) if applied(result) => {
                let mut files = in_patch(patch.text);
                for file in &mut files {
                    file.old_path = file.old_path.take().map(|old| patch.at(old));
                    file.path = patch.at(std::mem::take(&mut file.path));
                }
                // What a patch too long to be kept whole does not show.
                let paths = input["paths"].as_array().into_iter().flatten();
                let first = files.is_empty().then_some(&input["path"]);
                for path in first.into_iter().chain(paths) {
                    let known = |file: &Changed| {
                        Some(file.path.as_str()) == path.as_str()
                            || file.old_path.as_deref() == path.as_str()
                    };
                    if let Some(path) = said(path).filter(|_| !files.iter().any(known)) {
                        files.push(Changed::new(path, FileChange::Unknown));
                    }
                }
                files
            }
            Some(_) => Vec::new(),
            None => named(name, input, result).into_iter().collect(),
        };
    }
    for file in &mut files {
        file.path = absolute(&file.path, cwd);
        file.old_path = file.old_path.take().map(|old| absolute(&old, cwd));
    }
    let mut all = Files::default();
    files.into_iter().for_each(|file| all.add(file, ()));
    all.into_entries().map(|(file, ())| file).collect()
}

fn said(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|said| !said.is_empty())
}

/// Codex's `changes`, as its app server and its own file say them.
fn listed(input: &Value) -> Vec<Changed> {
    let changes = input["changes"].as_array().into_iter().flatten();
    let files = changes.filter_map(|change| {
        let path = said(&change["path"])?;
        let kind = &change["kind"];
        let to = said(&kind["move_path"]).or_else(|| said(&change["move_path"]));
        if let Some(to) = to.filter(|to| *to != path) {
            return Some(Changed {
                path: to.to_owned(),
                old_path: Some(path.to_owned()),
                change: FileChange::Renamed,
            });
        }
        let change = match kind.as_str().or_else(|| kind["type"].as_str()) {
            Some("add") => FileChange::Added,
            Some("delete") => FileChange::Deleted,
            Some("update") => FileChange::Modified,
            _ => FileChange::Unknown,
        };
        Some(Changed::new(path, change))
    });
    files.collect()
}

fn is_patch(name: &str) -> bool {
    ["apply_patch", "patch", "filechange"].contains(&name.to_ascii_lowercase().as_str())
}

/// The text of a patch, and the folder that the command which applied it went
/// to first.
struct Patch<'a> {
    text: &'a str,
    folder: Option<&'a str>,
}

impl Patch<'_> {
    fn at(&self, path: String) -> String {
        match self.folder {
            Some(folder) if !is_absolute(&path) => format!("{folder}/{path}"),
            _ => path,
        }
    }
}

fn patch_in<'a>(name: &str, input: &'a Value) -> Option<Patch<'a>> {
    let own = ["diff", "patch", "patchText", "input"];
    let own = own.iter().find_map(|key| input[*key].as_str());
    if is_patch(name) {
        let text = own.or_else(|| input.as_str()).unwrap_or_default();
        return Some(Patch { text, folder: None });
    }
    // `apply_patch <<'EOF'` in a shell, which Codex runs as the tool.
    if !["shell", "bash", "exec_command", "local_shell"]
        .contains(&name.to_ascii_lowercase().as_str())
    {
        return None;
    }
    let command = [&input["command"], &input["cmd"]]
        .into_iter()
        .find(|command| !command.is_null())?;
    let command = command
        .as_str()
        .or_else(|| command.as_array()?.last()?.as_str())?;
    let (before, patch) = ["apply_patch", "applypatch"]
        .iter()
        .find_map(|name| command.split_once(name))?;
    let begins = patch.find("*** Begin Patch")?;
    let between = patch[..begins].trim();
    if !between.starts_with("<<") && !["", "'", "\""].contains(&between) {
        return None;
    }
    let folder = before
        .trim()
        .strip_prefix("cd ")
        .and_then(|to| to.strip_suffix("&&"));
    Some(Patch {
        text: &patch[begins..],
        folder: folder.map(|folder| folder.trim().trim_matches(['"', '\''])),
    })
}

/// Whether the result of a patch says it was applied. Codex's own file has
/// failures and refusals that no flag marks. They can go on with lines of the
/// file, which can say anything.
fn applied(result: &str) -> bool {
    // Old output can be taken out of a saved chat, and most patches went well.
    if result.starts_with("[This output was removed") {
        return true;
    }
    let starts = ["Success", "Added ", "Modified ", "Deleted "];
    let mut lines = result.lines().map(str::trim_start);
    lines
        .find_map(|line| match line {
            _ if starts.iter().any(|start| line.starts_with(start)) => Some(true),
            _ if ["failed", "Failed", "rejected"]
                .iter()
                .any(|word| line.contains(word)) =>
            {
                Some(false)
            }
            _ => None,
        })
        .unwrap_or(false)
}

fn in_patch(patch: &str) -> Vec<Changed> {
    let mut files: Vec<Changed> = Vec::new();
    for line in patch.lines() {
        let is = |start: &str| {
            line.strip_prefix(start)
                .map(str::trim)
                .filter(|path| !path.is_empty())
        };
        if let Some(path) = is("*** Add File: ") {
            files.push(Changed::new(path, FileChange::Added));
        } else if let Some(path) = is("*** Update File: ") {
            files.push(Changed::new(path, FileChange::Modified));
        } else if let Some(path) = is("*** Delete File: ") {
            files.push(Changed::new(path, FileChange::Deleted));
        } else if let (Some(path), Some(file)) = (is("*** Move to: "), files.last_mut()) {
            if file.change == FileChange::Modified && file.path != path {
                let old = std::mem::replace(&mut file.path, path.to_owned());
                file.old_path = Some(old);
                file.change = FileChange::Renamed;
            }
        }
    }
    files
}

/// The one file that a tool for it names.
fn named(name: &str, input: &Value, result: &str) -> Option<Changed> {
    let name = name.to_ascii_lowercase();
    let change = match name.as_str() {
        // Claude, Copilot, OpenCode, Pi; Gemini and Antigravity.
        "edit"
        | "multiedit"
        | "edit_file"
        | "replace"
        | "replace_file_content"
        | "multi_replace_file_content"
        | "str_replace"
        | "notebookedit" => FileChange::Modified,
        "write" | "write_file" | "write_to_file" => FileChange::Unknown,
        "create" => FileChange::Added,
        "str_replace_editor" => match input["command"].as_str()? {
            "view" => return None,
            "create" => FileChange::Unknown,
            _ => FileChange::Modified,
        },
        _ => return None,
    };
    if result.starts_with("No changes made") {
        return None;
    }
    // Codex's chats have a tool of an MCP server by its bare name. One of a
    // code host's is for a file there.
    if ["owner", "repo", "repository", "project_id"]
        .iter()
        .any(|key| !input[*key].is_null())
    {
        return None;
    }
    let keys = [
        "file_path",
        "filePath",
        "notebook_path",
        "path",
        "Path",
        "TargetFile",
    ];
    let path = keys.iter().find_map(|key| said(&input[*key]))?;
    let replaces = ["old_string", "oldString", "old_str"]
        .iter()
        .find_map(|key| input[*key].as_str());
    let change = match change {
        FileChange::Unknown if result.starts_with("File created") => FileChange::Added,
        FileChange::Unknown if result.contains("has been updated") => FileChange::Modified,
        // Where nothing was to be replaced, there was nothing.
        FileChange::Modified if replaces == Some("") => FileChange::Added,
        change => change,
    };
    Some(Changed::new(path, change))
}

/// By its form, as a chat can be of another computer.
pub(crate) fn is_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with('/')
        || path.starts_with("\\\\")
        || (bytes.len() > 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\'))
}

pub(crate) fn absolute(path: &str, cwd: Option<&str>) -> String {
    let home = || {
        Some(
            directories::BaseDirs::new()?
                .home_dir()
                .to_str()?
                .to_owned(),
        )
    };
    // A folder that is none says nothing of where the file is.
    let cwd = cwd.filter(|cwd| is_absolute(cwd));
    // Pi takes an address too.
    let path = match path.strip_prefix("file://") {
        Some(of_drive) if is_absolute(of_drive.trim_start_matches('/')) => {
            of_drive.trim_start_matches('/')
        }
        Some(rest) if is_absolute(rest) => rest,
        _ => path,
    };
    let whole = match path.strip_prefix("~/") {
        Some(rest) => home().map_or(path.to_owned(), |home| format!("{home}/{rest}")),
        None => match cwd.filter(|_| !is_absolute(path)) {
            Some(cwd) => format!("{cwd}/{path}"),
            None => path.to_owned(),
        },
    };
    if !is_absolute(&whole) {
        return whole;
    }
    // Only a Windows path has `\` between its parts.
    let windows = !whole.starts_with('/');
    let (separator, separators): (&str, &[char]) = if windows {
        ("\\", &['/', '\\'])
    } else {
        ("/", &['/'])
    };
    // The parts that no `..` leaves: the drive, or the computer and its share.
    let (root, fixed) = match windows {
        true if whole.starts_with("\\\\") => ("\\\\", 2),
        true => ("", 1),
        false => ("/", 0),
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in whole.split(separators) {
        match part {
            "" | "." => {}
            ".." if parts.len() > fixed => {
                parts.pop();
            }
            ".." => {}
            part => parts.push(part),
        }
    }
    format!("{root}{}", parts.join(separator))
}

/// Files in the order they were last changed, each once.
#[derive(Debug)]
struct Files<T> {
    /// `None` where one was that changed again.
    entries: Vec<Option<(Changed, T)>>,
    /// Where the file with a path is.
    at: HashMap<String, usize>,
}

impl<T> Default for Files<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            at: HashMap::new(),
        }
    }
}

impl<T> Files<T> {
    fn get(&self, path: &str) -> Option<&(Changed, T)> {
        self.entries[*self.at.get(path)?].as_ref()
    }

    fn take(&mut self, path: &str) -> Option<(Changed, T)> {
        self.entries[self.at.remove(path)?].take()
    }

    fn into_entries(self) -> impl Iterator<Item = (Changed, T)> {
        self.entries.into_iter().flatten()
    }

    /// `file` changed after all that are here.
    fn add(&mut self, mut file: Changed, of: T) {
        use FileChange as F;
        let before = self.take(&file.path).map(|(file, _)| file);
        if file.change == F::Renamed {
            let old = file.old_path.as_deref().and_then(|old| self.take(old));
            if let Some((old, _)) = old {
                // It came to be here, or had yet another name.
                match old.change {
                    F::Added => {
                        let was_there = before.is_some_and(|before| before.change != F::Added);
                        file.change = if was_there { F::Modified } else { F::Added };
                        file.old_path = None;
                    }
                    F::Renamed => file.old_path = old.old_path,
                    _ => {}
                }
            }
            if file.old_path.as_deref() == Some(&file.path) {
                (file.change, file.old_path) = (F::Modified, None);
            }
        } else if let Some(before) = before {
            match (before.change, file.change) {
                // Its first name is gone too.
                (F::Renamed, F::Deleted) => file.old_path = before.old_path,
                (_, F::Deleted) => {}
                (F::Renamed, _) => file = before,
                // Gone and back.
                (F::Deleted, _) => file.change = F::Modified,
                // "Added" can be written over what was there.
                (F::Added, _) | (_, F::Added | F::Unknown) => file.change = before.change,
                _ => {}
            }
        }
        self.at.insert(file.path.clone(), self.entries.len());
        self.entries.push(Some((file, of)));
    }
}

fn item(
    file: Changed,
    by: By,
    via: Via,
    shared: bool,
    timestamp: Option<String>,
) -> ConversationItem {
    ConversationItem::File {
        linked: Linked {
            id: file.path.clone(),
            link: Link {
                open: Opens::File,
                target: file.path.clone(),
            },
            by,
            via,
            timestamp,
        },
        path: file.path,
        old_path: file.old_path,
        change: file.change,
        shared,
        more: None,
    }
}

/// At most [`MOST`] of `files`, the last one with the number of the others.
fn capped(
    files: Vec<Changed>,
    item: impl Fn(Changed) -> ConversationItem,
) -> Vec<ConversationItem> {
    let over = files.len().saturating_sub(MOST) as u64;
    let mut items: Vec<_> = files.into_iter().take(MOST).map(item).collect();
    if let Some(ConversationItem::File { more, .. }) = items.last_mut().filter(|_| over > 0) {
        *more = Some(over);
    }
    items
}

/// The `file` items of the call `tool_use_id`.
pub fn tool_items(
    tool_use_id: &str,
    files: Vec<Changed>,
    timestamp: Option<String>,
) -> Vec<ConversationItem> {
    let timestamp = timestamp.or_else(decisions::now);
    capped(files, |file| {
        let by = By {
            who: Who::Agent,
            session: None,
            tool_use_id: Some(tool_use_id.to_owned()),
        };
        item(file, by, Via::Tool, false, timestamp.clone())
    })
}

/// The `file` items of what changed in the folder during a turn and no tool
/// named. `shared`: other agents worked there too.
pub fn folder_items(
    files: Vec<Changed>,
    shared: bool,
    timestamp: Option<String>,
) -> Vec<ConversationItem> {
    capped(files, |file| {
        let by = By {
            who: Who::Agent,
            session: None,
            tool_use_id: None,
        };
        item(file, by, Via::Folder, shared, timestamp.clone())
    })
}

impl super::ConversationStore {
    /// The files that tools named in the chat of `session_id` `during` that
    /// time, oldest first. Blocks when the session is over: then the chat is
    /// read from the store.
    pub(crate) fn named(&self, session_id: &str, during: Range<i64>) -> Vec<Changed> {
        let is_over = |log: &TailLog| {
            log.is_importing() || log.saved.as_ref().is_some_and(|saved| saved.ended)
        };
        if let Some(log) = self.logs.get(session_id).filter(|log| !is_over(log)) {
            return named_in(&log.items, during);
        }
        let read = self.snapshot_window(session_id, None, None, None);
        read.map_or_else(Vec::new, |read| named_in(&read.items, during))
    }

    /// Whether the chat of `session_id` is to get files of its folder when the
    /// message that is being written is over.
    pub(crate) fn has_files_waiting(&self, session_id: &str) -> bool {
        let is_file = |item: &ConversationItem| matches!(item, ConversationItem::File { .. });
        let log = self.logs.get(session_id);
        log.is_some_and(|log| log.beside.waiting.iter().any(is_file))
    }
}

fn named_in(items: &[ConversationItem], during: Range<i64>) -> Vec<Changed> {
    let files = items.iter().filter_map(|item| match item {
        ConversationItem::File {
            path,
            old_path,
            change,
            linked,
            ..
        } if linked.via == Via::Tool => {
            let when = decisions::at(linked.timestamp.as_ref())?.unix_timestamp_nanos();
            // Whole milliseconds, as the engine's own times.
            let when = when.div_euclid(1_000_000) as i64;
            during.contains(&when).then(|| Changed {
                path: path.clone(),
                old_path: old_path.clone(),
                change: *change,
            })
        }
        _ => None,
    });
    files.collect()
}

/// What [`changed_files`] says of two items.
fn of_call(call: &ConversationItem, result: &ConversationItem, cwd: Option<&str>) -> Vec<Changed> {
    match (call, result) {
        (
            ConversationItem::ToolUse { name, input, .. },
            ConversationItem::ToolResult {
                content, is_error, ..
            },
        ) => changed_files(name, input, (content, *is_error), cwd),
        _ => Vec::new(),
    }
}

/// [`super::beside::Derive::of_result`].
pub(super) fn of_result(
    cwd: Option<&str>,
    call: &ConversationItem,
    result: &ConversationItem,
) -> Vec<ConversationItem> {
    let ConversationItem::ToolResult {
        tool_use_id,
        timestamp,
        ..
    } = result
    else {
        return Vec::new();
    };
    tool_items(tool_use_id, of_call(call, result, cwd), timestamp.clone())
}

/// A file as `sessions.changedFiles` gives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    #[serde(flatten)]
    pub file: Changed,
    pub via: Via,
    /// Other agents worked in the folder too: it may have been one of them.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub shared: bool,
    /// The folder shows the last change, and a tool of the agent's made one
    /// before it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub edited: bool,
    /// Where it belongs among the others: `item`, or the message it landed
    /// behind though it is of the turn before.
    #[serde(skip)]
    place: u64,
    /// The item (`item_ids`) that says it: the last one.
    pub item: u64,
    /// The item of the user's message that the turn began with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
}

/// What changed in a part of a chat, told from its end to its beginning.
#[derive(Default)]
pub struct Gather {
    cwd: Option<String>,
    /// Only items after this one.
    since: Option<u64>,
    /// Newest first.
    found: Vec<Entry>,
    /// Of `found`, those whose turn was not come to.
    no_turn: Vec<usize>,
    /// Calls whose files are items of the chat; their results are still to
    /// come.
    told: HashSet<String>,
    /// Results whose call is still to come.
    results: HashMap<String, (u64, ConversationItem)>,
    /// How many more there were than there are items.
    more: u64,
    /// When the first item looked at happened.
    from: Option<String>,
}

/// See [`Gather::files`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ChangedFiles {
    /// In the order they were last changed.
    pub files: Vec<Entry>,
    /// How many changed before those.
    pub more: u64,
}

impl Gather {
    pub fn new(cwd: Option<String>, since: Option<u64>) -> Self {
        Self {
            cwd,
            since,
            ..Self::default()
        }
    }

    /// Whether what comes before can no longer say anything.
    pub fn is_done(&self) -> bool {
        self.no_turn.is_empty() && self.results.is_empty()
    }

    /// When the oldest item in the part happened.
    pub fn from(&self) -> Option<&str> {
        self.from.as_deref()
    }

    /// Look at `items`, oldest first, whose last is right before what was
    /// looked at already.
    pub fn add(&mut self, items: &[ConversationItem], ids: &[u64]) {
        for (item, &id) in items.iter().zip(ids).rev() {
            let inside = self.since.is_none_or(|since| id > since);
            if let Some(at) = time_of(item).as_ref().filter(|_| inside) {
                self.from = Some(at.clone());
            }
            match item {
                ConversationItem::File {
                    path,
                    old_path,
                    change,
                    shared,
                    more,
                    linked,
                } if inside => {
                    if let Some(call) = &linked.by.tool_use_id {
                        self.told.insert(call.clone());
                        // A call can be answered twice.
                        self.results.remove(call);
                    }
                    self.more += more.unwrap_or_default();
                    let file = Changed {
                        path: path.clone(),
                        old_path: old_path.clone(),
                        change: *change,
                    };
                    self.found(Entry {
                        file,
                        via: linked.via,
                        shared: *shared,
                        edited: false,
                        item: id,
                        place: id,
                        turn: None,
                        tool_use_id: linked.by.tool_use_id.clone(),
                        timestamp: linked.timestamp.clone(),
                    });
                }
                ConversationItem::ToolResult { tool_use_id, .. } if inside => {
                    if !self.told.remove(tool_use_id) {
                        self.results.insert(tool_use_id.clone(), (id, item.clone()));
                    }
                }
                ConversationItem::ToolUse { id: call, .. } => {
                    self.told.remove(call);
                    let Some((id, result)) = self.results.remove(call) else {
                        continue;
                    };
                    for file in of_call(item, &result, self.cwd.as_deref())
                        .into_iter()
                        .rev()
                    {
                        self.found(Entry {
                            file,
                            via: Via::Tool,
                            shared: false,
                            edited: false,
                            item: id,
                            place: id,
                            turn: None,
                            tool_use_id: Some(call.clone()),
                            timestamp: time_of(&result).clone(),
                        });
                    }
                }
                ConversationItem::UserMessage { timestamp, .. } => {
                    let sent = decisions::at(timestamp.as_ref());
                    let found = &mut self.found;
                    self.no_turn.retain(|at| {
                        let file = &mut found[*at];
                        // The folder is looked at after the turn, when the next
                        // may have begun. A call goes by its place.
                        let later = file.via == Via::Folder
                            && sent > decisions::at(file.timestamp.as_ref())
                            && file.timestamp.is_some();
                        if later {
                            file.place = id;
                        } else if id < file.item {
                            file.turn = Some(id);
                        }
                        file.turn.is_none()
                    });
                }
                _ => {}
            }
        }
    }

    /// What is looked at from now on is another chat, in the folder `cwd`, which
    /// went before. Its items have smaller ids.
    pub fn before_it(&mut self, cwd: Option<String>) {
        self.cwd = cwd;
        self.no_turn.clear();
        self.told.clear();
        self.results.clear();
    }

    fn found(&mut self, entry: Entry) {
        self.no_turn.push(self.found.len());
        self.found.push(entry);
    }

    /// Each file once, the newest `limit` of them.
    pub fn files(mut self, limit: usize) -> ChangedFiles {
        // A result can come long after its call, and after other calls.
        self.found.reverse();
        self.found.sort_by_key(|entry| entry.place);
        let mut files = Files::<Entry>::default();
        for entry in self.found {
            // A tool that named it in the same turn says more than the folder.
            let before = files.get(&entry.file.path);
            let by_tool = before.is_some_and(|(file, before)| {
                before.via == Via::Tool
                    && before.turn == entry.turn
                    && file.change != FileChange::Deleted
            });
            let mut of = entry.clone();
            if by_tool && entry.via == Via::Folder && entry.file.change != FileChange::Deleted {
                (of.via, of.shared) = (Via::Tool, false);
                of.tool_use_id = before.and_then(|(_, before)| before.tool_use_id.clone());
            }
            let old = entry
                .file
                .old_path
                .as_deref()
                .and_then(|old| files.get(old));
            let mut earlier = before.into_iter().chain(old);
            of.edited = of.via == Via::Folder
                && earlier.any(|(_, before)| before.via == Via::Tool || before.edited);
            files.add(entry.file, of);
        }
        let mut entries: Vec<Entry> = files
            .into_entries()
            .map(|(file, of)| Entry { file, ..of })
            .collect();
        let over = entries.len().saturating_sub(limit);
        entries.drain(..over);
        ChangedFiles {
            files: entries,
            more: self.more + over as u64,
        }
    }
}

fn time_of(item: &ConversationItem) -> &Option<String> {
    use ConversationItem as I;
    match item {
        I::UserMessage { timestamp, .. }
        | I::AssistantText { timestamp, .. }
        | I::ToolUse { timestamp, .. }
        | I::ToolResult { timestamp, .. } => timestamp,
        _ => &None,
    }
}
