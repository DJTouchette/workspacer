//! What Codex refused by itself at a sandboxed access level, for the chat and
//! for how the turn ended. (Claude's is `claude_stream`'s `Refusals`.)
//!
//! Codex has no notification for it. Observed on CLI 0.180.0:
//!
//! - a command that failed and whose output reads like a sandbox stopped it is
//!   a `commandExecution` item that ends `failed` with [`DENIED`] as its whole
//!   output. That is Codex's guess: a test run that prints the word "sandbox"
//!   gets it too. What the command really printed is in the thread's rollout
//!   file only;
//! - one that ran for a while before that keeps its real output;
//! - a tool that needs approval, where the level never asks, is an
//!   `mcpToolCall` that fails with [`NEEDS_APPROVAL`];
//! - a refused edit, or a refused request to run outside the sandbox, sends
//!   nothing at all. Only the rollout has it, as the call's output
//!   ([`EDIT_REFUSED`], [`ESCALATION_REFUSED`]).
//!
//! Most models run their tools from a script (a call named `exec`), so in the
//! rollout one call can hold several, and a refusal is a line of its output.
//!
//! A command the network was kept from looks like any other failure, so it is
//! not told apart. A subagent's refused edits are in a rollout of its own,
//! which is not read.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

use serde_json::Value;
use workspacer_kernel::sidebar::status::asks_tool;
use workspacer_kernel::CodexAccess;

use super::translate::command_text;
use crate::providers::{codex_rollout, AgentUpdate};
use crate::session::conversation::Decision;

const DENIED: &str = "Command denied by sandbox";
/// What a write the sandbox stops prints on Linux, in any case (Node and Go
/// spell it small).
const READ_ONLY: &str = "read-only file system";
/// The same on macOS and Windows. Said without a sandbox too, so they count
/// only beside Codex's own guess. On Linux it is the network that is refused
/// this way, not a file.
const STOPPED: &[&str] = if cfg!(target_os = "linux") {
    &[]
} else {
    &[
        "operation not permitted",
        "access is denied",
        "access to the path",
    ]
};
/// What makes Codex guess, beside those: a command that printed one of these
/// failed by itself.
const SOUNDS_LIKE: [&str; 6] = [
    "operation not permitted",
    "permission denied",
    "sandbox",
    "seccomp",
    "landlock",
    "failed to write file",
];
const NEEDS_APPROVAL: &str = "requires approval, but approval policy is never";
const EDIT_REFUSED: [&str; 2] = [
    "patch rejected: writing outside of the project; rejected by user approval settings",
    "patch rejected: writing is blocked by read-only sandbox; rejected by user approval settings",
];
const ESCALATION_REFUSED: &str = "approval policy is Never; reject command — you cannot ask for \
     escalated permissions if the approval policy is Never";
/// How the answer of a script that goes on begins; a `wait` call has the rest.
const STILL_RUNNING: &str = "Script running";
/// What a script may put before a refusal it prints (`err `, `Error: `).
const LEAD_CHARS: usize = 40;
/// How much of a refused call its turn's reason names.
const WHAT_CHARS: usize = 70;
/// The most of a rollout read at once. A longer stretch is one tool's output;
/// what it holds is skipped to its end.
const MAX_READ: u64 = 4 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Refusals {
    /// The turn is stuck on a refusal until a call made after it works.
    stuck: bool,
    /// The agent has been told of it. Calls of the same response start after
    /// the refusal too, and are no way past it.
    knows: bool,
    /// The calls made since it knows, not finished yet.
    since: HashSet<String>,
    /// Commands Codex guesses the sandbox stopped, until the rollout tells.
    guessed: Vec<(String, String)>,
    rollout: Rollout,
}

/// The updates one frame adds: some belong before what it says itself, some
/// after.
#[derive(Default)]
pub(super) struct Told {
    pub before: Vec<AgentUpdate>,
    pub after: Vec<AgentUpdate>,
}

impl Refusals {
    /// Follow one app-server frame of a session at `access`.
    pub(super) fn follow(
        &mut self,
        frame: &Value,
        thread: Option<&str>,
        access: CodexAccess,
    ) -> Told {
        let mut told = Told::default();
        // Where Codex keeps the thread, as it says when it is started, resumed
        // or forked: a profile can have a home of its own.
        for thread in [
            frame.pointer("/result/thread"),
            frame.pointer("/params/thread"),
        ] {
            self.rollout.told(thread.unwrap_or(&Value::Null));
        }
        let method = frame.get("method").and_then(Value::as_str).unwrap_or("");
        let params = frame.get("params").unwrap_or(&Value::Null);
        let own = params
            .get("threadId")
            .and_then(Value::as_str)
            .is_none_or(|of| Some(of) == thread);
        if method == "turn/started" && own {
            self.forget();
            self.rollout.missed = false;
        }
        if let Some(thread) = thread.filter(|thread| self.rollout.thread != *thread) {
            self.rollout.join(thread);
        }
        if !access.is_sandboxed() {
            if own && method == "turn/completed" {
                self.rollout.skip();
            }
            // Switched in the middle of the turn: nothing refuses any more.
            if self.forget() {
                told.after.push(AgentUpdate::Unblocked);
            }
            return told;
        }
        // Somebody was asked: how this turn goes on is their answer.
        if own && method.ends_with("/requestApproval") && self.forget() {
            told.after.push(AgentUpdate::Unblocked);
        }
        if own
            && matches!(
                method,
                "item/started" | "thread/tokenUsage/updated" | "turn/completed"
            )
        {
            for row in self.rollout.read() {
                self.settle(&row, access, &mut told.before);
                if let Some((tool, about, why)) = refused_in_rollout(&row, access) {
                    // It has no card of its own to stand on.
                    told.before
                        .push(self.refuse(&row.call, tool, &about, why, false, true));
                }
            }
        }
        if own && method == "turn/completed" {
            for (call, command) in std::mem::take(&mut self.guessed) {
                told.before.push(probably(&call, &command, true, access));
            }
        }
        // It comes after all the calls of a response and before the next one.
        if own && method == "thread/tokenUsage/updated" {
            self.knows = self.stuck;
        }
        let Some(item) = params.get("item") else {
            return told;
        };
        let text = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or("");
        let (id, kind) = (text("id"), text("type"));
        if !matches!(
            kind,
            "commandExecution" | "fileChange" | "mcpToolCall" | "webSearch"
        ) {
            return told;
        }
        match method {
            "item/started" if own && self.knows => {
                self.since.insert(id.to_owned());
            }
            "item/completed" => match refused(kind, item, access) {
                Some(Refusal::Said { tool, about, why }) => {
                    self.since.remove(id);
                    told.after
                        .push(self.refuse(id, &tool, &about, why, true, own));
                }
                Some(Refusal::Guessed(command)) => {
                    self.since.remove(id);
                    if own {
                        self.guessed.push((id.to_owned(), command));
                    } else {
                        told.after.push(probably(id, &command, false, access));
                    }
                }
                None if self.since.remove(id) && text("status") == "completed" => {
                    self.forget();
                    told.after.push(AgentUpdate::Unblocked);
                }
                None => {}
            },
            _ => {}
        }
        told
    }

    /// Whether the sandbox stopped the commands Codex guesses it did, by what
    /// the call they were made in printed.
    fn settle(&mut self, row: &Answered, access: CodexAccess, told: &mut Vec<AgentUpdate>) {
        let goes_on = row.output.starts_with(STILL_RUNNING);
        // A script's commands have ids of their own.
        let (here, later) = std::mem::take(&mut self.guessed)
            .into_iter()
            .partition(|(id, _)| row.script || *id == row.call);
        self.guessed = later;
        let printed = row.printed().to_lowercase();
        let prints = |marks: &[&str]| marks.iter().any(|mark| printed.contains(mark));
        for (id, command) in here {
            if prints(&[READ_ONLY]) || prints(STOPPED) {
                told.push(self.refuse(&id, "shell", &command, sandboxed(access), true, true));
            } else if goes_on {
                self.guessed.push((id, command));
            } else if row.script && !prints(&SOUNDS_LIKE) {
                // The script did not say what the command printed.
                told.push(probably(&id, &command, true, access));
            }
            // Else it failed by itself.
        }
    }

    /// The user wrote to the agent. Whether the turn was stuck until now.
    pub(super) fn forget(&mut self) -> bool {
        self.since.clear();
        self.knows = false;
        std::mem::take(&mut self.stuck)
    }

    /// `carded`: the call has its own card in the chat. `own`: it is the
    /// session's, not a subagent's, so the turn is stuck on it.
    fn refuse(
        &mut self,
        call: &str,
        tool: &str,
        about: &str,
        why: &str,
        carded: bool,
        own: bool,
    ) -> AgentUpdate {
        let holds = own.then(|| {
            self.stuck = true;
            self.knows = false;
            self.since.clear();
            let first = about.trim().lines().next().unwrap_or("");
            let mut what = asks_tool(tool, first);
            if what.chars().count() > WHAT_CHARS {
                what = what.chars().take(WHAT_CHARS).collect::<String>() + "…";
            }
            format!("Codex refused {what} ({why})")
        });
        let note = if own {
            format!("Codex: {why}")
        } else {
            format!("A subagent’s call. Codex: {why}")
        };
        let about = Some(about.trim()).filter(|about| !about.is_empty());
        AgentUpdate::Blocked {
            decision: Decision::blocked(call, tool, about, &note, carded),
            holds,
        }
    }
}

/// A command that the sandbox may have stopped, where nothing tells for sure.
/// The turn is not held on a guess.
fn probably(call: &str, command: &str, own: bool, access: CodexAccess) -> AgentUpdate {
    let whose = if own { "" } else { "A subagent’s call. " };
    let why = sandboxed(access);
    let note = format!("{whose}Codex: its sandbox probably stopped this ({why})");
    AgentUpdate::Blocked {
        decision: Decision::blocked(call, "shell", Some(command), &note, true),
        holds: None,
    }
}

/// The command without the shell Codex runs it in (`/bin/bash -lc '…'`).
fn as_written(command: &str) -> &str {
    command
        .split_once(" -lc '")
        .filter(|(shell, _)| shell.starts_with('/') && !shell.contains(' '))
        .and_then(|(_, rest)| rest.strip_suffix('\''))
        .filter(|inner| !inner.contains('\''))
        .unwrap_or(command)
}

/// Why the sandbox refuses, in the words of the level's own description.
fn sandboxed(access: CodexAccess) -> &'static str {
    match access {
        CodexAccess::ReadOnly => "this session is read only",
        _ => "this session changes files in its own folder only",
    }
}

const NEVER_ASKS: &str = "this needs your approval, and this session never asks";

enum Refusal {
    Said {
        tool: String,
        about: String,
        why: &'static str,
    },
    /// A command, by Codex's guess.
    Guessed(String),
}

/// What Codex refused of a finished item.
fn refused(kind: &str, item: &Value, access: CodexAccess) -> Option<Refusal> {
    let text = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or("");
    if text("status") != "failed" {
        return None;
    }
    match kind {
        "commandExecution" => {
            let output = text("aggregatedOutput");
            let command = command_text(item).unwrap_or_default();
            let command = as_written(&command).to_owned();
            if output.trim() == DENIED {
                return Some(Refusal::Guessed(command));
            }
            output
                .to_lowercase()
                .contains(READ_ONLY)
                .then(|| Refusal::Said {
                    tool: "shell".into(),
                    about: command,
                    why: sandboxed(access),
                })
        }
        "mcpToolCall" => {
            let error = item.get("error")?.get("message")?.as_str()?;
            error.contains(NEEDS_APPROVAL).then(|| Refusal::Said {
                tool: format!("{}.{}", text("server"), text("tool")),
                about: String::new(),
                why: NEVER_ASKS,
            })
        }
        _ => None,
    }
}

/// An answered call's refused edit or escalation: its tool, what it was for,
/// and why.
fn refused_in_rollout(
    row: &Answered,
    access: CodexAccess,
) -> Option<(&'static str, String, &'static str)> {
    // A whole line or a whole JSON string, so a file that only quotes one does
    // not count.
    let ends = |text: &str, refusal: &str| {
        text.trim_end()
            .strip_suffix(refusal)
            .is_some_and(|lead| lead.is_empty() || row.script && lead.len() < LEAD_CHARS)
    };
    let printed = row.printed();
    let says = |refusal: &str| {
        let whole = std::iter::once(printed);
        row.output.lines().any(|line| ends(line, refusal))
            || row.script
                && printed.contains(refusal)
                && whole.chain(printed.lines()).any(|text| {
                    serde_json::from_str::<Value>(text)
                        .is_ok_and(|json| any_text(&json, &|text| ends(text, refusal)))
                })
    };
    if EDIT_REFUSED.iter().any(|refusal| says(refusal)) {
        return Some(("edit", files_of(&row.input), sandboxed(access)));
    }
    says(ESCALATION_REFUSED).then(|| {
        let command = serde_json::from_str::<Value>(&row.input)
            .ok()
            .and_then(|args| {
                let command = args.get("cmd").or_else(|| args.get("command"))?;
                command_text(&serde_json::json!({ "command": command }))
            })
            .unwrap_or_default();
        ("shell", command, NEVER_ASKS)
    })
}

fn any_text(json: &Value, is: &dyn Fn(&str) -> bool) -> bool {
    match json {
        Value::String(text) => is(text),
        Value::Array(parts) => parts.iter().any(|part| any_text(part, is)),
        Value::Object(parts) => parts.values().any(|part| any_text(part, is)),
        _ => false,
    }
}

/// The files of the patch in a call's input, which may be a script. Nothing
/// for more than one patch: which of them was refused is not said.
fn files_of(input: &str) -> String {
    if input.matches("*** Begin Patch").count() != 1 {
        return String::new();
    }
    let input = input.replace("\\n", "\n");
    let files: Vec<&str> = input
        .lines()
        .filter_map(|line| {
            ["*** Add File: ", "*** Update File: ", "*** Delete File: "]
                .iter()
                .find_map(|mark| line.strip_prefix(mark))
        })
        .map(str::trim)
        .collect();
    files.join("\n")
}

/// One answered call in the rollout.
struct Answered {
    call: String,
    /// The call is a script, which may have made several.
    script: bool,
    input: String,
    output: String,
}

impl Answered {
    /// Its output without what Codex puts above it.
    fn printed(&self) -> &str {
        let printed = self.output.split_once("Output:\n");
        printed.map_or(self.output.as_str(), |(_, printed)| printed)
    }
}

/// The rollout of the running turn, read as it grows.
#[derive(Default)]
struct Rollout {
    thread: String,
    path: Option<PathBuf>,
    /// The last thread Codex described, its file, and how long that was.
    known: Option<(String, PathBuf, u64)>,
    /// Read up to here: always the start of a line.
    at: u64,
    /// The calls not answered yet, by id, with what they ask.
    calls: HashMap<String, (bool, String)>,
    /// The file was looked for in vain this turn.
    missed: bool,
}

impl Rollout {
    /// Take where the thread is kept from Codex's description of it: the
    /// answer to its start, resume or fork, before any turn of ours in it.
    fn told(&mut self, thread: &Value) {
        let text = |key: &str| thread.get(key).and_then(Value::as_str);
        if let (Some(id), Some(path)) = (text("id"), text("path")) {
            let at = std::fs::metadata(path).map_or(0, |file| file.len());
            self.known = Some((id.to_owned(), path.into(), at));
            if id == self.thread && self.path.is_none() {
                (self.path, self.at) = (Some(path.into()), at);
            }
        }
    }

    /// Follow `thread` from here on. What its file holds already is told, or
    /// of before this session. (Not judged as a turn starts: by the time its
    /// frame is read, the file may have some of that turn.)
    fn join(&mut self, thread: &str) {
        self.calls.clear();
        self.thread = thread.to_owned();
        (self.path, self.at, self.missed) = (None, 0, false);
        if let Some((_, path, at)) = self.known.as_ref().filter(|(id, ..)| id == thread) {
            (self.path, self.at) = (Some(path.clone()), *at);
        } else {
            self.skip();
        }
    }

    /// Leave out what is there.
    fn skip(&mut self) {
        self.calls.clear();
        let file = self.locate().and_then(|path| std::fs::metadata(path).ok());
        self.at = file.map_or(self.at, |file| file.len());
    }

    fn locate(&mut self) -> Option<&PathBuf> {
        // Looking for it walks the sessions folder: once a turn at most.
        if self.path.is_none() && !self.missed {
            self.path = codex_rollout::rollout_for_thread(&self.thread);
            self.missed = self.path.is_none();
        }
        self.path.as_ref()
    }

    /// The calls answered since the last read. Nothing on any trouble: this
    /// only adds to what the app-server says.
    fn read(&mut self) -> Vec<Answered> {
        let at = self.at;
        let Some(text) = self.locate().and_then(|path| new_text(path, at)) else {
            return Vec::new();
        };
        // A row still being written waits for the next read.
        let Some(end) = text.iter().rposition(|byte| *byte == b'\n') else {
            if text.len() as u64 >= MAX_READ {
                self.at += text.len() as u64;
            }
            return Vec::new();
        };
        self.at += end as u64 + 1;
        text[..end]
            .split(|byte| *byte == b'\n')
            .filter_map(|line| self.row(line))
            .collect()
    }

    fn row(&mut self, line: &[u8]) -> Option<Answered> {
        let row: Value = serde_json::from_slice(line).ok()?;
        let payload = row.get("payload")?;
        let text = |key: &str| payload.get(key).and_then(Value::as_str);
        let call = text("call_id")?;
        match text("type")? {
            "function_call" => {
                // `wait` answers with the rest of a script.
                let script = text("name") == Some("wait");
                let input = (script, text("arguments")?.to_owned());
                self.calls.insert(call.to_owned(), input);
                None
            }
            "custom_tool_call" => {
                let script = text("name") == Some("exec");
                let input = (script, text("input")?.to_owned());
                self.calls.insert(call.to_owned(), input);
                None
            }
            "function_call_output" | "custom_tool_call_output" => {
                let (script, input) = self.calls.remove(call)?;
                let output = match payload.get("output")? {
                    Value::String(output) => output.clone(),
                    parts => {
                        let parts = parts.as_array()?.iter();
                        let parts = parts.filter_map(|part| part.get("text")?.as_str());
                        parts.collect::<Vec<_>>().join("\n")
                    }
                };
                Some(Answered {
                    call: call.to_owned(),
                    script,
                    input,
                    output,
                })
            }
            _ => None,
        }
    }
}

fn new_text(path: &PathBuf, at: u64) -> Option<Vec<u8>> {
    let mut file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() <= at {
        return None;
    }
    file.seek(SeekFrom::Start(at)).ok()?;
    let mut text = Vec::new();
    file.take(MAX_READ).read_to_end(&mut text).ok()?;
    Some(text)
}

#[cfg(test)]
mod tests;
