//! What is taken out of an old chat: what tools put out, and the long strings
//! they were given. The row, its ids, its time and whether the call failed
//! stay, so nothing that reads the chat or joins a provider's file to it can
//! tell it from a whole one, and a reader sees that something was removed.
//!
//! Never touched is what an app makes something of: a board, a plan, a diff, a
//! list of tasks, questions, a started agent. Which calls those are, and where
//! the apps read them, is listed at [`keeps`].
//!
//! It works on the stored JSON and not on a [`super::ConversationItem`], so a
//! field of a later version stays.

use serde_json::{Map, Value};

use super::ConversationItem;
use crate::store::chats::aging::Output;

/// A string of a tool's input is short up to this many characters.
const SHORT: usize = 1000;
/// This much of a longer one stays: titles and labels are made of its start.
const HEAD: usize = 400;
/// In the body of an item that something was taken out of.
const MARK: &str = "cleared";
const REMOVED: &str =
    "[This output was removed to save space: Workspacer keeps tool output for a limited time]";

/// What of a call stays whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Keeps {
    input: bool,
    result: bool,
}

const NOTHING: Keeps = Keeps {
    input: false,
    result: false,
};
const INPUT: Keeps = Keeps {
    input: true,
    result: false,
};
const ALL: Keeps = Keeps {
    input: true,
    result: true,
};

/// The name of a tool without what a provider puts in front of it
/// (`mcp__workspacer__x`, `mcp_workspacer_x`, `workspacer-x`, `functions.x`),
/// in small letters and without `_`, `-` and spaces.
fn plain(name: &str) -> String {
    let name = name.to_lowercase();
    let name = name.rsplit("__").next().unwrap_or(&name);
    let name = name.rsplit(['.', ':', '/']).next().unwrap_or(name);
    let letters: String = name.chars().filter(|c| c.is_alphanumeric()).collect();
    for before in ["mcpworkspacer", "workspacer"] {
        if let Some(rest) = letters.strip_prefix(before).filter(|it| !it.is_empty()) {
            return rest.to_owned();
        }
    }
    letters
}

/// What of the call `name` with `input` an app makes a card of:
///
/// | Call | Input | Result | Read by |
/// |---|---|---|---|
/// | a board (`publish_board`) | its summary | its id, title, version | native `conversation/boards.rs`, `/m-next` `boardOf` |
/// | a started agent (`spawn_agent`, `Agent`, `Task`, `invoke_subagent`, `codex_agent`) | its task | its session | native `presentation.rs`, `/m-next` `spawnedId` |
/// | a workflow | name, run | its run | native `presentation.rs` |
/// | tasks and plans (`TodoWrite`, `TaskCreate`…, `update_plan`, `ExitPlanMode`) | all | all | native `decision.rs`, `/m-next`, `workspacer transcript` |
/// | questions (`AskUserQuestion`, `request_user_input`) | all | the answers | `conversation/decisions.rs` |
/// | a change to files, by name or by the shape of its input | all (the diff) | - | native `presentation.rs`, `tool_preview.rs`, `/m-next` `editedFiles`, `apps/tui` `types.rs` |
/// | `report_progress` | the note | - | `session/summary_source.rs` |
fn keeps(name: &str, input: &Value) -> Keeps {
    let name = plain(name);
    let is = |names: &[&str]| names.contains(&name.as_str());
    let ends = |ends: &[&str]| ends.iter().any(|end| name.ends_with(end));
    let cards = ends(&[
        "publishboard",
        "spawnagent",
        "askuserquestion",
        "exitplanmode",
    ]) || name.contains("workflow")
        || name.starts_with("requestuserinput")
        || name.starts_with("todo")
        || is(&[
            "agent",
            "task",
            "invokesubagent",
            "codexagent",
            "taskcreate",
            "taskupdate",
            "tasklist",
            "taskget",
            "updateplan",
            "enterplanmode",
        ])
        || has(input, &["plan", "questions", "todos"]);
    if cards {
        return ALL;
    }
    let edits = is(&[
        "edit",
        "editfile",
        "multiedit",
        "strreplaceeditor",
        "strreplacebasededittool",
        "write",
        "writefile",
        "createfile",
        "notebookedit",
        "applypatch",
        "patch",
    ]);
    if edits || ends(&["reportprogress"]) || changes_files(input) {
        return INPUT;
    }
    NOTHING
}

fn has(input: &Value, keys: &[&str]) -> bool {
    keys.iter().any(|key| input.get(key).is_some())
}

/// Whether an app finds a change to files in `input`, whatever the tool is
/// called: an ACP agent may call it "Update main.rs".
fn changes_files(input: &Value) -> bool {
    const OLD: [&str; 5] = ["old_string", "oldString", "old_str", "oldText", "Target"];
    const NEW: [&str; 5] = [
        "new_string",
        "newString",
        "new_str",
        "newText",
        "Replacement",
    ];
    const PATH: [&str; 7] = [
        "file_path",
        "notebook_path",
        "path",
        "filePath",
        "Path",
        "TargetFile",
        "filename",
    ];
    const CONTENT: [&str; 4] = ["content", "Content", "text", "file_text"];
    if let Value::String(text) = input {
        return is_patch(text);
    }
    has(input, &["changes", "edits", "diff", "patch"])
        || has(input, &OLD)
        || has(input, &NEW)
        || has(input, &PATH) && has(input, &CONTENT)
        || input
            .get("input")
            .and_then(Value::as_str)
            .is_some_and(is_patch)
}

fn is_patch(text: &str) -> bool {
    [
        "*** Begin Patch",
        "*** Update File:",
        "*** Add File:",
        "*** Delete File:",
        "diff --git ",
    ]
    .iter()
    .any(|sign| text.contains(sign))
}

/// The body of `item` without what goes, or `None` when it stays as it is.
pub(super) fn trimmed(item: &Output) -> Option<String> {
    let mut body: Map<String, Value> = serde_json::from_str(&item.body).ok()?;
    if body.get(MARK) == Some(&Value::Bool(true)) {
        return None;
    }
    let changed = match item.kind.as_str() {
        "tool_result" => {
            let call = item.call.as_deref();
            let call = call.and_then(|call| serde_json::from_str::<Value>(call).ok());
            let kept = match &call {
                Some(call) => keeps(call["name"].as_str().unwrap_or_default(), &call["input"]),
                None => NOTHING,
            };
            // Without its call, what it says is all there is to go by.
            let orphan = call.is_none() && looks_like_a_card(&body);
            !kept.result && !orphan && clear(&mut body, "content")
        }
        "command_output" => clear(&mut body, "output"),
        "tool_use" => {
            let input = body.get("input").unwrap_or(&Value::Null);
            let name = body.get("name").and_then(Value::as_str);
            if keeps(name.unwrap_or_default(), input).input {
                return None;
            }
            body.get_mut("input").is_some_and(shorten)
        }
        _ => false,
    };
    if !changed {
        return None;
    }
    body.insert(MARK.into(), Value::Bool(true));
    Some(Value::Object(body).to_string())
}

/// Whether `held` is what stays of a call or a result like `whole`.
pub(super) fn is_cut_from(held: &ConversationItem, whole: &ConversationItem) -> bool {
    use ConversationItem::{ToolResult, ToolUse};
    match (held, whole) {
        (ToolResult { content, .. }, ToolResult { .. }) => content == REMOVED,
        (
            ToolUse { name, input, .. },
            ToolUse {
                name: n, input: i, ..
            },
        ) if name == n => {
            let mut cut = i.clone();
            shorten(&mut cut) && cut == *input
        }
        _ => false,
    }
}

fn clear(body: &mut Map<String, Value>, key: &str) -> bool {
    match body.get_mut(key) {
        Some(Value::String(text)) if !text.trim().is_empty() => {
            *text = REMOVED.to_owned();
            true
        }
        _ => false,
    }
}

/// A board or a started agent, as their tools answer.
fn looks_like_a_card(body: &Map<String, Value>) -> bool {
    let Some(text) = body.get("content").and_then(Value::as_str) else {
        return false;
    };
    let is_board = text.contains("published") && text.contains("id: ") && text.contains("title: ");
    // Maybe in a text within JSON, its quotes escaped.
    let names = ["sessionId", "runId", "run_id"];
    let is_started = text.len() < 64 * 1024 && names.iter().any(|name| text.contains(name));
    is_board || is_started
}

/// Shorten every long string in `value`. Whether there was one.
fn shorten(value: &mut Value) -> bool {
    match value {
        Value::String(text) => {
            let long = text.chars().count();
            if long <= SHORT {
                return false;
            }
            let head = text
                .char_indices()
                .nth(HEAD)
                .map_or(text.len(), |(at, _)| at);
            text.truncate(head);
            text.push_str(&format!(
                "…\n[{} more characters were removed to save space]",
                long - HEAD
            ));
            true
        }
        // Every one of them, not only the first.
        Value::Array(items) => items
            .iter_mut()
            .fold(false, |any, item| shorten(item) | any),
        Value::Object(map) => map
            .values_mut()
            .fold(false, |any, item| shorten(item) | any),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn result(call: Option<Value>, content: &str) -> Option<Value> {
        let body = json!({"tool_use_id": "t", "content": content, "is_error": true,
            "timestamp": "2026-01-02T03:04:05Z", "later": 1});
        let item = Output {
            id: 2,
            kind: "tool_result".into(),
            body: body.to_string(),
            call: call.map(|call| call.to_string()),
        };
        trimmed(&item).map(|body| serde_json::from_str(&body).unwrap())
    }

    fn of(name: &str, input: Value) -> Option<Value> {
        Some(json!({"id": "t", "name": name, "input": input}))
    }

    fn input(name: &str, input: Value) -> Option<Value> {
        let item = Output {
            id: 1,
            kind: "tool_use".into(),
            body: json!({"id": "t", "name": name, "input": input}).to_string(),
            call: None,
        };
        let body: Option<Value> = trimmed(&item).map(|body| serde_json::from_str(&body).unwrap());
        body.map(|body| body["input"].clone())
    }

    #[test]
    fn a_result_says_that_it_was_removed_and_keeps_the_rest() {
        let call = of("Bash", json!({"command": "ls"}));
        let cut = result(call.clone(), &"long ".repeat(9000)).unwrap();
        assert_eq!(cut["content"], REMOVED);
        assert_eq!(cut["tool_use_id"], "t");
        assert_eq!(cut["is_error"], true);
        assert_eq!(cut["timestamp"], "2026-01-02T03:04:05Z");
        assert_eq!(cut["later"], 1, "a field this version does not know");
        // Once is enough, and nothing to remove is nothing removed.
        let again = Output {
            id: 2,
            kind: "tool_result".into(),
            body: cut.to_string(),
            call: call.as_ref().map(Value::to_string),
        };
        assert_eq!(trimmed(&again), None);
        assert_eq!(result(call, ""), None);
    }

    #[test]
    fn results_that_become_a_card_stay() {
        for name in [
            "publish_board",
            "mcp__workspacer__publish_board",
            "mcp_workspacer_publish_board",
            "workspacer_publish_board",
            "workspacer-publish_board",
            "spawn_agent",
            "functions.spawn_agent",
            "mcp__workspacer__spawn_agent",
            "Agent",
            "Task",
            "task",
            "invoke_subagent",
            "codex_agent",
            "run_workflow",
            "Workflow",
            "TodoWrite",
            "TaskCreate",
            "TaskUpdate",
            "TaskList",
            "update_plan",
            "ExitPlanMode",
            "AskUserQuestion",
            "request_user_input",
        ] {
            assert_eq!(result(of(name, json!({})), "x"), None, "{name}");
            let long = json!({"summary": "s".repeat(5000)});
            assert_eq!(input(name, long), None, "{name}");
        }
        // Whose call is not in the chat.
        assert_eq!(result(None, "published version 2\nid: ab\ntitle: T"), None);
        assert_eq!(result(None, r#"{"sessionId":"s"}"#), None);
        assert!(result(None, "some output").is_some());
    }

    #[test]
    fn what_shows_as_a_diff_stays_by_name_or_by_shape() {
        let long = "x".repeat(5000);
        for (name, given) in [
            (
                "Edit",
                json!({"file_path": "a", "old_string": long, "new_string": "b"}),
            ),
            ("Write", json!({"file_path": "a", "content": long})),
            ("MultiEdit", json!({"edits": [{"old_string": long}]})),
            (
                "apply_patch",
                json!({"changes": [{"path": "a", "diff": long}]}),
            ),
            ("apply_patch", json!(format!("*** Begin Patch\n{long}"))),
            (
                "Update main.rs",
                json!({"path": "a", "oldText": "b", "newText": long}),
            ),
            ("replace", json!({"TargetFile": "a", "Replacement": long})),
            (
                "anything",
                json!({"input": format!("*** Update File: a\n{long}")}),
            ),
            ("mcp__workspacer__report_progress", json!({"note": long})),
        ] {
            assert_eq!(input(name, given.clone()), None, "{name}");
            // What the tool answered is only text.
            assert!(result(of(name, given), "done").is_some(), "{name}");
        }
    }

    #[test]
    fn long_strings_of_other_inputs_keep_their_start() {
        let long = format!("echo {}", "é".repeat(5000));
        let given = json!({"command": long, "timeout": 5, "env": ["short", {"a": long}]});
        let cut = input("Bash", given).unwrap();
        let command = cut["command"].as_str().unwrap();
        assert!(command.starts_with("echo ééé"));
        assert!(command.ends_with("[4605 more characters were removed to save space]"));
        assert_eq!(cut["timeout"], 5);
        assert_eq!(cut["env"][0], "short");
        assert_ne!(cut["env"][1]["a"], json!(long));
        assert_eq!(input("Bash", json!({"command": "ls"})), None);
    }

    #[test]
    fn a_kind_or_a_body_it_does_not_know_stays() {
        let item = |kind: &str, body: &str| Output {
            id: 1,
            kind: kind.into(),
            body: body.into(),
            call: None,
        };
        assert_eq!(trimmed(&item("hologram", r#"{"content": "x"}"#)), None);
        assert_eq!(trimmed(&item("tool_result", "not json")), None);
        assert_eq!(trimmed(&item("tool_result", r#"{"content": [1]}"#)), None);
        let output = trimmed(&item("command_output", r#"{"output": "x"}"#)).unwrap();
        assert!(output.contains("removed"));
    }
}
