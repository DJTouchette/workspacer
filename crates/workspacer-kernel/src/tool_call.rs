//! What a tool call does, whichever provider's tool it is. A saved chat keeps
//! each call under the provider's own tool name and with its own input; this
//! is the one place that knows them, for everybody who reads a chat.
//!
//! Clients that cannot call this get [`ToolCall::for_clients`] from the engine
//! with the call, as `call`.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// What kind of call it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    /// Reads a file.
    Read,
    /// Changes files.
    Edit,
    /// Writes a whole file.
    Write,
    /// Deletes files.
    Delete,
    /// Runs a command.
    Command,
    /// A tool of the Hub ([`hub_tool`]).
    Hub,
    /// Anything else: a search, a subagent, another server's tool.
    #[default]
    Other,
}

impl ToolKind {
    /// Whether files are different after it.
    pub fn changes_files(self) -> bool {
        matches!(self, Self::Edit | Self::Write | Self::Delete)
    }
}

/// A tool call as [`tool_call`] reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolCall<'a> {
    /// What kind of call it is.
    pub kind: ToolKind,
    /// The files it reads or changes, as far as it says so.
    pub files: Vec<ToolFile<'a>>,
    /// The command it runs.
    pub command: Option<Cow<'a, str>>,
}

/// One file of a call, and what the call does to it as far as it says so.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolFile<'a> {
    /// The path as the agent gave it.
    pub path: &'a str,
    /// Old text and new text, for each place. A new file's old text is empty.
    pub texts: Vec<(&'a str, &'a str)>,
    /// Or its part of a patch.
    patch: &'a str,
}

/// A line of a patch.
enum Line<'a> {
    Added(&'a str),
    Removed(&'a str),
    Between,
}

impl ToolFile<'_> {
    /// Lines that are new.
    pub fn added(&self) -> usize {
        let new = self.texts.iter().map(|(_, new)| new.lines().count());
        let lines = patch_lines(self.patch);
        new.sum::<usize>() + lines.filter(|line| matches!(line, Line::Added(_))).count()
    }

    /// Lines that are gone.
    pub fn removed(&self) -> usize {
        let old = self.texts.iter().map(|(old, _)| old.lines().count());
        let lines = patch_lines(self.patch);
        old.sum::<usize>()
            + lines
                .filter(|line| matches!(line, Line::Removed(_)))
                .count()
    }

    /// Old and new text of each place that changes.
    pub fn edits(&self) -> Vec<(String, String)> {
        let texts = self.texts.iter();
        let mut edits: Vec<_> = texts
            .map(|(old, new)| ((*old).into(), (*new).into()))
            .collect();
        let (mut old, mut new) = (String::new(), String::new());
        for line in patch_lines(self.patch).chain([Line::Between]) {
            let over = match line {
                Line::Added(_) => false,
                // Removed after added is another place.
                Line::Removed(_) => !new.is_empty(),
                Line::Between => !old.is_empty() || !new.is_empty(),
            };
            if over {
                edits.push((std::mem::take(&mut old), std::mem::take(&mut new)));
            }
            match line {
                Line::Added(line) => new.extend([line, "\n"]),
                Line::Removed(line) => old.extend([line, "\n"]),
                Line::Between => {}
            }
        }
        edits
    }

    /// The change as a diff: its part of the patch, or the old and new lines.
    pub fn diff(&self) -> String {
        let mut diff = String::new();
        for (old, new) in &self.texts {
            old.lines().for_each(|line| diff.extend(["-", line, "\n"]));
            new.lines().for_each(|line| diff.extend(["+", line, "\n"]));
        }
        self.patch
            .lines()
            .for_each(|line| diff.extend([line, "\n"]));
        diff
    }
}

impl ToolCall<'_> {
    /// Whether the name and the input said all there is to know.
    pub fn is_told(&self) -> bool {
        match self.kind {
            ToolKind::Other => false,
            ToolKind::Hub => true,
            ToolKind::Command => self.command.is_some(),
            ToolKind::Read | ToolKind::Delete => !self.files.is_empty(),
            ToolKind::Edit | ToolKind::Write => {
                let says = |file: &ToolFile| !file.texts.is_empty() || !file.patch.is_empty();
                self.files.iter().any(says)
            }
        }
    }

    /// The call as the engine tells clients, which need no list of tools then:
    /// `{kind, tool?, files?: [{path, added, removed}], command?}`. `None`
    /// where there is nothing to tell.
    pub fn for_clients(&self, name: &str) -> Option<Value> {
        /// As much of a command as a line of a chat shows.
        const COMMAND_CHARS: usize = 300;
        if self.kind == ToolKind::Other {
            return None;
        }
        let mut told = json!({ "kind": self.kind });
        if self.kind == ToolKind::Hub {
            told["tool"] = json!(hub_tool(name));
        }
        if !self.files.is_empty() {
            let files = self.files.iter().map(
                |file| json!({"path": file.path, "added": file.added(), "removed": file.removed()}),
            );
            told["files"] = files.collect();
        }
        if let Some(command) = &self.command {
            told["command"] = command
                .chars()
                .take(COMMAND_CHARS)
                .collect::<String>()
                .into();
        }
        Some(told)
    }
}

/// The Hub's own tool a call named `name` is, for a name that says its server.
/// Codex leaves the server out: there the name is the tool's.
pub fn hub_tool(name: &str) -> Option<&str> {
    if let Some(rest) = name.strip_prefix("mcp__") {
        // Claude. There may be more than one server of ours.
        let (server, tool) = rest.split_once("__")?;
        return server.starts_with("workspacer").then_some(tool);
    }
    // Antigravity, Copilot, OpenCode.
    [
        "mcp_workspacer_",
        "workspacer__",
        "workspacer-",
        "workspacer_",
        "workspacer:",
    ]
    .iter()
    .find_map(|server| name.strip_prefix(server))
}

/// A tool's name without the server or namespace before it.
pub fn own_name(name: &str) -> &str {
    let name = hub_tool(name).unwrap_or(name);
    if name.contains(' ') {
        // A title, from an ACP agent that does not name its tools.
        return name;
    }
    let name = name.rsplit("__").next().unwrap_or(name);
    let name = name.rsplit(':').next().unwrap_or(name);
    name.rsplit('.').next().unwrap_or(name)
}

const PATH: &[&str] = &[
    "file_path",
    "filePath",
    "path",
    "Path",
    "notebook_path",
    "filename",
    "TargetFile",
    "AbsolutePath",
];
const OLD: &[&str] = &["old_string", "oldString", "old_str", "oldText", "Target"];
const NEW: &[&str] = &[
    "new_string",
    "newString",
    "new_str",
    "newText",
    "Replacement",
    "new_source",
    // Of a whole file.
    "content",
    "Content",
    "file_text",
];
const PATCH: &[&str] = &["diff", "patch", "patchText", "input"];
const COMMAND: &[&str] = &["command", "cmd", "CommandLine"];

fn text<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| value.get(key)?.as_str())
}

fn path(value: &Value) -> Option<&str> {
    let path = text(value, PATH)?.trim();
    (!path.is_empty()).then_some(path)
}

/// What a call of the tool `name` with `input` does.
pub fn tool_call<'a>(name: &str, input: &'a Value) -> ToolCall<'a> {
    // What an ACP agent says about a call beside its input (see `acp`).
    let acp = &input["acp"];
    let kind = match by_name(name, input) {
        ToolKind::Other => by_acp(acp),
        kind => kind,
    };
    let mut call = ToolCall {
        kind,
        ..ToolCall::default()
    };
    match kind {
        ToolKind::Read => call.files.extend(path(input).map(|path| ToolFile {
            path,
            ..ToolFile::default()
        })),
        ToolKind::Command => call.command = command(input),
        kind if kind.changes_files() => call.files = changed(input, kind),
        _ => return call,
    }
    if !call.is_told() {
        let files = acp_files(acp);
        if call.files.is_empty() || acp["diffs"].is_array() {
            call.files = files;
        }
    }
    call
}

fn by_name(name: &str, input: &Value) -> ToolKind {
    if hub_tool(name).is_some() {
        return ToolKind::Hub;
    }
    match own_name(name).to_ascii_lowercase().as_str() {
        "edit" | "edit_file" | "multiedit" | "notebookedit" | "str_replace" | "apply_patch"
        | "git_apply_patch" | "patch" => ToolKind::Edit,
        "write" | "write_file" | "create_file" => ToolKind::Write,
        "read" | "read_file" | "view_image" => ToolKind::Read,
        "bash" | "shell" | "shell_command" | "local_shell" | "exec_command" | "run_command"
        | "run_shell_command" | "terminal" | "powershell" => ToolKind::Command,
        // One tool that does it all, and says which in `command`.
        "str_replace_editor" | "str_replace_based_edit_tool" => match input["command"].as_str() {
            Some("view") => ToolKind::Read,
            Some("create") => ToolKind::Write,
            _ => ToolKind::Edit,
        },
        // Words other servers' tools go by too.
        "create" if input["file_text"].is_string() => ToolKind::Write,
        "view" if path(input).is_some() => ToolKind::Read,
        "delete" | "delete_file" if path(input).is_some() => ToolKind::Delete,
        _ => ToolKind::Other,
    }
}

fn command(input: &Value) -> Option<Cow<'_, str>> {
    let commands = COMMAND.iter().filter_map(|key| match input.get(key)? {
        Value::String(command) => Some(Cow::Borrowed(command.as_str())),
        Value::Array(words) => {
            let words: Vec<&str> = words.iter().filter_map(Value::as_str).collect();
            Some(Cow::Owned(words.join(" ")))
        }
        _ => None,
    });
    commands
        .into_iter()
        .find(|command| !command.trim().is_empty())
}

/// The files an edit, a write or a deletion is about.
fn changed(input: &Value, kind: ToolKind) -> Vec<ToolFile<'_>> {
    // Codex: each file with its part of the patch.
    if let Some(changes) = input["changes"].as_array() {
        return changes.iter().flat_map(codex_change).collect();
    }
    let path = path(input);
    let patch = input.as_str().or_else(|| text(input, PATCH));
    let mut files = patch.map(files_of_patch).unwrap_or_default();
    // A patch that was cut short still has them all here.
    for path in input["paths"].as_array().into_iter().flatten() {
        let path = path.as_str().unwrap_or_default();
        if !path.is_empty() && files.iter().all(|file| file.path != path) {
            files.push(ToolFile {
                path,
                ..ToolFile::default()
            });
        }
    }
    let (Some(path), true) = (path, files.is_empty()) else {
        return files;
    };
    let edits = match &input["edits"] {
        Value::Array(edits) => edits.as_slice(),
        // Some models send Pi the one edit itself.
        edit @ Value::Object(_) => std::slice::from_ref(edit),
        _ => std::slice::from_ref(input),
    };
    vec![ToolFile {
        path,
        texts: match kind {
            ToolKind::Delete => Vec::new(),
            _ => edits.iter().filter_map(old_and_new).collect(),
        },
        patch: patch.unwrap_or_default(),
    }]
}

fn old_and_new(edit: &Value) -> Option<(&str, &str)> {
    let (old, new) = (text(edit, OLD), text(edit, NEW));
    (old.is_some() || new.is_some()).then(|| (old.unwrap_or_default(), new.unwrap_or_default()))
}

/// One of the `changes` of Codex's app-server (`FileUpdateChange`). The `diff`
/// of a new or deleted file is the file itself.
fn codex_change(change: &Value) -> Vec<ToolFile<'_>> {
    let diff = text(change, PATCH).unwrap_or_default();
    let Some(path) = path(change) else {
        return files_of_patch(diff);
    };
    let kind = &change["kind"];
    let (texts, patch) = match kind["type"].as_str().or(kind.as_str()) {
        Some("add") => (vec![("", diff)], ""),
        Some("delete") => (vec![(diff, "")], ""),
        _ => (old_and_new(change).into_iter().collect(), diff),
    };
    let moved = kind["move_path"].as_str().map(|path| ToolFile {
        path,
        ..ToolFile::default()
    });
    let file = ToolFile { path, texts, patch };
    [file].into_iter().chain(moved).collect()
}

/// The files of a whole patch, in the format of `apply_patch` or of `git diff`.
fn files_of_patch(patch: &str) -> Vec<ToolFile<'_>> {
    const HEADERS: &[&str] = &["*** Update File: ", "*** Add File: ", "*** Delete File: "];
    let mut files: Vec<ToolFile> = Vec::new();
    // The file being read: its name once a header has said it, and where its
    // part begins.
    let (mut path, mut from, mut at) = ("", 0, 0);
    let mut old_header = false;
    let mut lines = patch.split_inclusive('\n').peekable();
    while let Some(whole) = lines.next() {
        let line = whole.trim_end_matches(['\n', '\r']);
        // A file of a unified diff begins with a pair of headers. The new path
        // of a deleted one is /dev/null.
        let next_is_new = lines.peek().is_some_and(|next| next.starts_with("+++ "));
        let old = line.strip_prefix("--- ").filter(|_| next_is_new);
        let new = line.strip_prefix("+++ ").filter(|_| old_header);
        let named = HEADERS.iter().find_map(|header| line.strip_prefix(header));
        let begins = named.is_some() || old.is_some() || line.starts_with("diff --git ");
        if begins && !path.is_empty() {
            files.push(ToolFile {
                path,
                patch: &patch[from..at],
                ..ToolFile::default()
            });
            (path, from) = ("", at);
        }
        let unified = old.or(new).filter(|file| *file != "/dev/null").map(|file| {
            let side = if old.is_some() { "a/" } else { "b/" };
            let file = file.split('\t').next().unwrap_or(file);
            file.strip_prefix(side).unwrap_or(file)
        });
        if let Some(file) = named.or(unified) {
            path = file.trim();
        }
        if let Some(to) = line.strip_prefix("*** Move to: ") {
            files.push(ToolFile {
                path: to.trim(),
                ..ToolFile::default()
            });
        }
        old_header = old.is_some();
        at += whole.len();
    }
    if !path.is_empty() {
        files.push(ToolFile {
            path,
            patch: &patch[from..],
            ..ToolFile::default()
        });
    }
    files
}

fn patch_lines(patch: &str) -> impl Iterator<Item = Line<'_>> {
    let mut lines = patch.lines().peekable();
    let mut old_header = false;
    std::iter::from_fn(move || {
        let line = lines.next()?;
        let next_is_new = lines.peek().is_some_and(|next| next.starts_with("+++ "));
        let header = old_header || (line.starts_with("--- ") && next_is_new);
        old_header = header && !old_header;
        Some(match line.as_bytes().first() {
            Some(b'+') if !header => Line::Added(&line[1..]),
            Some(b'-') if !header => Line::Removed(&line[1..]),
            _ => Line::Between,
        })
    })
}

// ── ACP ──────────────────────────────────────────────────────────────────

/// What an ACP agent's `tool_call` (or an update of one) says beside its input
/// and its name, for [`tool_call`] to find under `acp` in the input:
/// `{kind, locations?: [path], diffs?: [{path, oldText, newText}]}`. `None`
/// for a kind that touches no file and runs nothing.
pub fn acp_facts(update: &Value) -> Option<Value> {
    let listed = |key: &str| update[key].as_array().into_iter().flatten();
    let mut facts = json!({});
    if by_acp(update) != ToolKind::Other {
        facts["kind"] = update["kind"].clone();
    }
    let paths: Vec<&Value> = listed("locations").map(|at| &at["path"]).collect();
    if !paths.is_empty() {
        facts["locations"] = json!(paths);
    }
    let diffs = listed("content").filter(|content| content["type"] == "diff");
    let diffs = diffs.map(|diff| {
        json!({"path": diff["path"], "oldText": diff["oldText"], "newText": diff["newText"]})
    });
    let diffs: Vec<Value> = diffs.collect();
    if !diffs.is_empty() {
        facts["diffs"] = json!(diffs);
    }
    facts
        .as_object()
        .is_some_and(|facts| !facts.is_empty())
        .then_some(facts)
}

fn by_acp(acp: &Value) -> ToolKind {
    match acp["kind"].as_str() {
        Some("read") => ToolKind::Read,
        Some("edit" | "move") => ToolKind::Edit,
        Some("delete") => ToolKind::Delete,
        Some("execute") => ToolKind::Command,
        // Not every agent says a kind with a diff.
        None if acp["diffs"].is_array() => ToolKind::Edit,
        _ => ToolKind::Other,
    }
}

fn acp_files(acp: &Value) -> Vec<ToolFile<'_>> {
    let listed = |key: &str| acp[key].as_array().into_iter().flatten();
    let diffs: Vec<_> = listed("diffs")
        .filter_map(|diff| {
            Some(ToolFile {
                path: path(diff)?,
                texts: old_and_new(diff).into_iter().collect(),
                patch: "",
            })
        })
        .collect();
    if !diffs.is_empty() {
        return diffs;
    }
    let paths = listed("locations").filter_map(Value::as_str);
    paths
        .map(|path| ToolFile {
            path,
            ..ToolFile::default()
        })
        .collect()
}
